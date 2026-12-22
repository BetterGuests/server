use chrono::{Days, NaiveDate, TimeDelta, Utc};
use sqlx::PgPool;

use super::*;
use crate::bookings::{self, Booking, BookingService, CreateBookingInput, PostgresBookingStore};
use crate::calendars::{self, CalendarService, PostgresCalendarStore};
use crate::listings::{
    Address, CreateListingInput, ListingService, ListingType, PostgresListingStore, PropertyType,
};
use crate::third_party_integrations::pms::{ConnectionBook, PostgresConnectionStore, ProviderName};
use crate::{db, testing};

static CALENDAR_QUEUE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn sandbox(seen: &Seen) -> (u16, Value) {
    if seen.method == "POST" && seen.path == "/api/v1/properties" {
        return (201, json!({ "data": { "id": Uuid::new_v4().to_string() } }));
    }
    staging(seen)
}

struct Unfetched;

#[async_trait]
impl calendars::Fetcher for Unfetched {
    async fn fetch(&self, _: &str) -> Result<Vec<u8>, calendars::Error> {
        Ok(Vec::new())
    }
}

struct Place {
    pool: PgPool,
    migrator: PgPool,
    host: Uuid,
    listing: Uuid,
    first: NaiveDate,
}

impl Place {
    async fn open() -> Option<Self> {
        let pool = testing::pool().await?;
        let migrator = testing::migration_pool().await?;
        let host = testing::signed_up_account(&pool).await;
        let listing = ListingService::new(Arc::new(PostgresListingStore::new(pool.clone())))
            .create_listing(
                host,
                CreateListingInput {
                    title: "Channel House".to_owned(),
                    description: "A complete listing used by the channel manager test.".to_owned(),
                    address: Address {
                        line1: format!("6 Test Way {}", testing::unique_street_code()),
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
            .expect("create listing")
            .id;
        let place = Self {
            pool,
            migrator,
            host,
            listing,
            first: Utc::now().date_naive() + Days::new(40),
        };
        place
            .as_host(
                "UPDATE app.listings SET status = 'published', nightly_price_cents = 15000 WHERE id = $1",
            )
            .await;
        Some(place)
    }

    async fn as_host(&self, statement: &'static str) {
        let mut tx = db::user_tx(&self.pool, self.host).await.unwrap();
        let changed = sqlx::query(statement)
            .bind(self.listing)
            .execute(&mut *tx)
            .await
            .unwrap()
            .rows_affected();
        assert_eq!(changed, 1, "{statement}");
        tx.commit().await.unwrap();
    }

    async fn as_migrator(&self, statement: &'static str) {
        let changed = sqlx::query(statement)
            .bind(self.listing)
            .execute(&self.migrator)
            .await
            .unwrap()
            .rows_affected();
        assert_eq!(changed, 1, "{statement}");
    }

    async fn due_again(&self) {
        self.as_migrator(
            "UPDATE app.listing_channel_properties
             SET checked_at = '-infinity', retry_at = '-infinity' WHERE listing_id = $1",
        )
        .await;
    }

    fn day(&self, offset: u64) -> NaiveDate {
        self.first + Days::new(offset)
    }

    fn store(&self) -> PostgresChannelStore {
        PostgresChannelStore::new(self.pool.clone())
    }

    fn channels(&self, channex: &FakeChannex) -> ChannelService {
        ChannelService::new(
            Arc::new(channex.client()),
            Arc::new(self.store()),
            WEBHOOK_SECRET,
        )
    }

    fn calendar(&self) -> CalendarService {
        CalendarService::new(
            Arc::new(PostgresCalendarStore::new(self.pool.clone())),
            Arc::new(Unfetched),
        )
    }

    async fn book(&self, from: u64, to: u64) -> Result<(Uuid, Booking), bookings::Error> {
        let guest = testing::signed_up_account(&self.pool).await;
        BookingService::new(Arc::new(PostgresBookingStore::new(self.pool.clone())))
            .create_booking(
                guest,
                CreateBookingInput {
                    listing_id: self.listing,
                    starts_on: self.day(from),
                    ends_on: self.day(to),
                    expected_total_cents: None,
                },
            )
            .await
            .map(|booking| (guest, booking))
    }

    async fn cancel(&self, guest: Uuid, booking: Uuid) {
        let mut tx = db::user_tx(&self.pool, guest).await.unwrap();
        let cancelled = sqlx::query("UPDATE app.bookings SET status = 'cancelled' WHERE id = $1")
            .bind(booking)
            .execute(&mut *tx)
            .await
            .unwrap();
        assert_eq!(cancelled.rows_affected(), 1);
        tx.commit().await.unwrap();
    }

    fn outside(
        &self,
        property: &ChannelProperty,
        status: RevisionStatus,
        dates: (u64, u64),
        minute: i64,
    ) -> Revision {
        Revision {
            id: Uuid::new_v4().to_string(),
            booking_id: format!("outside-{}", self.listing),
            property_id: property.property_id.clone(),
            status,
            channel: "Airbnb".to_owned(),
            arrival: self.day(dates.0),
            departure: self.day(dates.1),
            currency: Some("USD".to_owned()),
            adults: 2,
            revised_at: Some(now() + TimeDelta::minutes(minute)),
            ..Revision::default()
        }
    }
}

fn sent(channex: &FakeChannex, property: &ChannelProperty, path: &str) -> Vec<Value> {
    channex
        .seen()
        .into_iter()
        .filter(|seen| {
            seen.path == path && seen.body["values"][0]["property_id"] == property.property_id
        })
        .map(|seen| seen.body["values"].clone())
        .collect()
}

fn on(values: &Value, night: NaiveDate) -> Value {
    values
        .as_array()
        .unwrap()
        .iter()
        .find(|value| value["date"] == night.to_string())
        .unwrap_or_else(|| panic!("{night} was not sent"))
        .clone()
}

#[tokio::test]
async fn an_outside_booking_blocks_its_dates_until_it_moves_or_is_cancelled() {
    let _queue = CALENDAR_QUEUE.lock().await;
    let Some(place) = Place::open().await else {
        return;
    };
    let channex = FakeChannex::start(sandbox).await;
    let property = place
        .channels(&channex)
        .connect(place.host, place.listing)
        .await
        .unwrap();
    let store = place.store();
    let made = place.outside(&property, RevisionStatus::New, (0, 3), 1);
    assert!(store.record(&made).await.unwrap());
    assert!(store.record(&made).await.unwrap());
    assert!(matches!(
        place.book(1, 2).await,
        Err(bookings::Error::BookingOverlaps)
    ));

    let overview = place
        .calendar()
        .overview(place.host, place.listing)
        .await
        .unwrap();
    assert_eq!(overview.blocks.len(), 1);
    assert_eq!(overview.blocks[0].feed_name, "Airbnb");
    assert!(overview.blocks[0].id.is_empty());

    let moved = place.outside(&property, RevisionStatus::Modified, (10, 12), 3);
    let overtaken = place.outside(&property, RevisionStatus::Modified, (20, 22), 2);
    assert!(store.record(&moved).await.unwrap());
    assert!(store.record(&overtaken).await.unwrap());
    place.book(1, 2).await.expect("the old dates are free");
    place
        .book(20, 22)
        .await
        .expect("an older change does not win");
    assert!(matches!(
        place.book(11, 13).await,
        Err(bookings::Error::BookingOverlaps)
    ));

    let cancelled = place.outside(&property, RevisionStatus::Cancelled, (10, 12), 5);
    let late = place.outside(&property, RevisionStatus::New, (10, 12), 4);
    assert!(store.record(&cancelled).await.unwrap());
    assert!(store.record(&late).await.unwrap());
    place
        .book(10, 12)
        .await
        .expect("a cancelled booking stays cancelled");

    let unknown = ChannelProperty {
        property_id: Uuid::new_v4().to_string(),
        ..property
    };
    let stray = place.outside(&unknown, RevisionStatus::New, (30, 32), 6);
    assert!(!store.record(&stray).await.unwrap());
}

#[tokio::test]
async fn an_outside_booking_on_booked_dates_is_kept_and_shown_as_a_conflict() {
    let _queue = CALENDAR_QUEUE.lock().await;
    let Some(place) = Place::open().await else {
        return;
    };
    let channex = FakeChannex::start(sandbox).await;
    let property = place
        .channels(&channex)
        .connect(place.host, place.listing)
        .await
        .unwrap();
    place.book(0, 3).await.unwrap();
    let clash = place.outside(&property, RevisionStatus::New, (0, 3), 1);
    assert!(place.store().record(&clash).await.unwrap());
    let calendar = place.calendar();
    let overview = calendar.overview(place.host, place.listing).await.unwrap();
    assert_eq!(overview.conflicts.len(), 1);
    assert_eq!(overview.conflicts[0].feed_name, "Airbnb");

    let block: Uuid = sqlx::query_scalar(
        "SELECT id FROM app.listing_calendar_blocks
         WHERE listing_id = $1 AND channel_booking_id IS NOT NULL",
    )
    .bind(place.listing)
    .fetch_one(&place.migrator)
    .await
    .unwrap();
    assert!(matches!(
        calendar.unblock(place.host, place.listing, block).await,
        Err(calendars::Error::BlockNotFound)
    ));
}

#[tokio::test]
async fn connecting_a_place_never_offers_dates_that_are_already_taken() {
    let _queue = CALENDAR_QUEUE.lock().await;
    let Some(place) = Place::open().await else {
        return;
    };
    place.book(0, 3).await.unwrap();
    let blocked = |offset: u64| place.day(offset).to_string();
    place
        .calendar()
        .block(place.host, place.listing, &blocked(10), &blocked(12))
        .await
        .unwrap();
    let channex = FakeChannex::start(sandbox).await;
    let property = place
        .channels(&channex)
        .connect(place.host, place.listing)
        .await
        .unwrap();
    let availability = sent(&channex, &property, "/api/v1/availability");
    assert_eq!(availability.len(), 1);
    assert_eq!(availability[0].as_array().unwrap().len(), 365);
    for (offset, open) in [(0, 0), (2, 0), (3, 1), (9, 1), (10, 0), (11, 0), (12, 1)] {
        assert_eq!(
            on(&availability[0], place.day(offset))["availability"],
            open,
            "night {offset}"
        );
    }
    let created = &channex.seen()[0].body["property"];
    assert_eq!(created["country"], "US");
    assert!(!created["timezone"].as_str().unwrap().is_empty());
}

#[tokio::test]
async fn every_change_to_a_place_reaches_the_channel_manager_once() {
    let _queue = CALENDAR_QUEUE.lock().await;
    let Some(place) = Place::open().await else {
        return;
    };
    let channex = FakeChannex::start(sandbox).await;
    let channels = place.channels(&channex);
    let property = channels.connect(place.host, place.listing).await.unwrap();
    let availability = || sent(&channex, &property, "/api/v1/availability");
    let sweep = async || {
        place.due_again().await;
        channels.sync().await.unwrap();
    };
    sweep().await;
    assert_eq!(availability().len(), 1, "nothing changed");

    let (guest, booking) = place.book(0, 2).await.unwrap();
    sweep().await;
    assert_eq!(availability().len(), 2);
    let latest = availability().pop().unwrap();
    assert_eq!(on(&latest, place.day(1))["availability"], 0);
    assert_eq!(on(&latest, place.day(2))["availability"], 1);

    place.cancel(guest, booking.id).await;
    sweep().await;
    let latest = availability().pop().unwrap();
    assert_eq!(on(&latest, place.day(1))["availability"], 1);

    let mut tx = db::user_tx(&place.pool, place.host).await.unwrap();
    sqlx::query(
        "INSERT INTO app.listing_night_rates (listing_id, night, price_cents) VALUES ($1, $2, 20050)",
    )
    .bind(place.listing)
    .bind(place.day(5))
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    sweep().await;
    let rates = sent(&channex, &property, "/api/v1/restrictions")
        .pop()
        .unwrap();
    assert_eq!(on(&rates, place.day(4))["rate"], "150.00");
    assert_eq!(on(&rates, place.day(5))["rate"], "200.50");

    let store = place.store();
    let made = place.outside(&property, RevisionStatus::New, (30, 32), 1);
    let gone = place.outside(&property, RevisionStatus::Cancelled, (30, 32), 2);
    store.record(&made).await.unwrap();
    sweep().await;
    let latest = availability().pop().unwrap();
    assert_eq!(on(&latest, place.day(30))["availability"], 0);
    assert_eq!(on(&latest, place.day(32))["availability"], 1);
    store.record(&gone).await.unwrap();
    sweep().await;
    let latest = availability().pop().unwrap();
    assert_eq!(on(&latest, place.day(30))["availability"], 1);

    let made = place.outside(&property, RevisionStatus::New, (30, 32), 3);
    let gone = place.outside(&property, RevisionStatus::Cancelled, (30, 32), 4);
    let before = availability().len();
    store.record(&made).await.unwrap();
    store.record(&gone).await.unwrap();
    sweep().await;
    assert_eq!(
        availability().len(),
        before + 1,
        "dates another site closed are opened again"
    );

    place
        .as_host("UPDATE app.listings SET status = 'paused' WHERE id = $1")
        .await;
    sweep().await;
    let latest = availability().pop().unwrap();
    assert!(
        latest
            .as_array()
            .unwrap()
            .iter()
            .all(|night| night["availability"] == 0)
    );
}

#[tokio::test]
async fn a_failed_send_is_tried_again_even_when_the_dates_change_back() {
    let _queue = CALENDAR_QUEUE.lock().await;
    let Some(place) = Place::open().await else {
        return;
    };
    let channex = FakeChannex::start(sandbox).await;
    let property = place
        .channels(&channex)
        .connect(place.host, place.listing)
        .await
        .unwrap();
    let broken = FakeChannex::start(|_| (429, json!({}))).await;
    let (guest, booking) = place.book(0, 2).await.unwrap();
    place.due_again().await;
    place.channels(&broken).sync().await.unwrap();
    assert_eq!(sent(&broken, &property, "/api/v1/availability").len(), 1);

    let waits: bool = sqlx::query_scalar(
        "SELECT retry_at > now() AND lease IS NULL
         FROM app.listing_channel_properties WHERE listing_id = $1",
    )
    .bind(place.listing)
    .fetch_one(&place.migrator)
    .await
    .unwrap();
    assert!(waits);

    place.cancel(guest, booking.id).await;
    place.due_again().await;
    place.channels(&channex).sync().await.unwrap();
    assert_eq!(sent(&channex, &property, "/api/v1/availability").len(), 2);
}

#[tokio::test]
async fn a_calendar_being_sent_is_not_sent_by_anyone_else() {
    let _queue = CALENDAR_QUEUE.lock().await;
    let Some(place) = Place::open().await else {
        return;
    };
    let store = place.store();
    let property = ChannelProperty {
        property_id: Uuid::new_v4().to_string(),
        room_type_id: ROOM.to_owned(),
        rate_plan_id: RATE.to_owned(),
    };
    store
        .link(place.host, place.listing, &property)
        .await
        .unwrap();
    let held = store.claim_calendar(place.listing).await.unwrap().unwrap();
    assert_eq!(held.nights.len(), 365);
    assert!(store.claim_calendar(place.listing).await.unwrap().is_none());
    let expired = ClaimedCalendar {
        lease: Uuid::new_v4(),
        ..held.clone()
    };
    store.finish_calendar(&expired, true).await.unwrap();
    assert!(store.claim_calendar(place.listing).await.unwrap().is_none());
    store.finish_calendar(&held, true).await.unwrap();
    assert!(store.claim_calendar(place.listing).await.unwrap().is_some());
}

#[tokio::test]
async fn a_host_cannot_connect_someone_elses_place() {
    let Some(place) = Place::open().await else {
        return;
    };
    let channex = FakeChannex::start(sandbox).await;
    let stranger = testing::signed_up_account(&place.pool).await;
    assert!(matches!(
        place
            .channels(&channex)
            .connect(stranger, place.listing)
            .await,
        Err(Error::ListingNotFound)
    ));
    assert!(channex.seen().is_empty());
}

fn all_closed(values: &Value) -> bool {
    values
        .as_array()
        .unwrap()
        .iter()
        .all(|night| night["availability"] == 0)
}

#[tokio::test]
async fn deleting_a_connected_place_closes_it_on_other_sites() {
    let _queue = CALENDAR_QUEUE.lock().await;
    let Some(place) = Place::open().await else {
        return;
    };
    let channex = FakeChannex::start(sandbox).await;
    let channels = place.channels(&channex);
    let property = channels.connect(place.host, place.listing).await.unwrap();
    ListingService::new(Arc::new(PostgresListingStore::new(place.pool.clone())))
        .delete_listing(place.host, place.listing)
        .await
        .unwrap();
    place.due_again().await;
    channels.sync().await.unwrap();
    let latest = sent(&channex, &property, "/api/v1/availability");
    assert!(all_closed(latest.last().unwrap()));
}

#[tokio::test]
async fn an_outside_booking_cannot_be_removed_even_by_an_older_server() {
    let _queue = CALENDAR_QUEUE.lock().await;
    let Some(place) = Place::open().await else {
        return;
    };
    let channex = FakeChannex::start(sandbox).await;
    let property = place
        .channels(&channex)
        .connect(place.host, place.listing)
        .await
        .unwrap();
    let made = place.outside(&property, RevisionStatus::New, (0, 3), 1);
    place.store().record(&made).await.unwrap();
    let mut tx = db::user_tx(&place.pool, place.host).await.unwrap();
    let removed = sqlx::query(
        "DELETE FROM app.listing_calendar_blocks WHERE listing_id = $1 AND feed_id IS NULL",
    )
    .bind(place.listing)
    .execute(&mut *tx)
    .await
    .unwrap();
    assert_eq!(removed.rows_affected(), 0);
}

#[tokio::test]
async fn a_place_kept_by_hospitable_is_never_offered_here() {
    let _queue = CALENDAR_QUEUE.lock().await;
    let Some(place) = Place::open().await else {
        return;
    };
    let channex = FakeChannex::start(sandbox).await;
    let channels = place.channels(&channex);
    let property = channels.connect(place.host, place.listing).await.unwrap();
    place
        .as_host(
            "INSERT INTO app.listing_pms_properties (listing_id, host_id, provider, property_id)
             SELECT id, host_id, 'hospitable', id::text FROM app.listings WHERE id = $1",
        )
        .await;
    place
        .as_host(
            "INSERT INTO app.host_pms_connections (host_id, provider)
             SELECT host_id, 'hospitable' FROM app.listings WHERE id = $1",
        )
        .await;
    place.due_again().await;
    channels.sync().await.unwrap();
    let latest = sent(&channex, &property, "/api/v1/availability");
    assert!(all_closed(latest.last().unwrap()));
    assert!(matches!(
        channels.connect(place.host, place.listing).await,
        Err(Error::ManagedElsewhere)
    ));

    PostgresConnectionStore::new(place.pool.clone())
        .disconnect(place.host, &ProviderName::from("hospitable"))
        .await
        .unwrap();
    channels.connect(place.host, place.listing).await.unwrap();
    let latest = sent(&channex, &property, "/api/v1/availability");
    assert_eq!(on(latest.last().unwrap(), place.day(0))["availability"], 1);
}

#[tokio::test]
async fn a_place_stays_held_after_its_unreadable_booking_leaves_the_feed() {
    let _queue = CALENDAR_QUEUE.lock().await;
    let Some(place) = Place::open().await else {
        return;
    };
    let channex = FakeChannex::start(sandbox).await;
    let channels = place.channels(&channex);
    let property = channels.connect(place.host, place.listing).await.unwrap();
    let missed = place.outside(&property, RevisionStatus::New, (10, 12), 1);
    let store = place.store();
    store.hold(&property.property_id, &missed.id).await.unwrap();
    store.hold(&property.property_id, &missed.id).await.unwrap();
    place.book(0, 2).await.unwrap();
    for _ in 0..2 {
        place.due_again().await;
        channels.sync().await.unwrap();
        let latest = sent(&channex, &property, "/api/v1/availability");
        assert!(all_closed(latest.last().unwrap()));
        assert_eq!(latest.last().unwrap().as_array().unwrap().len(), 2);
    }

    assert!(store.record(&missed).await.unwrap());
    place.due_again().await;
    channels.sync().await.unwrap();
    let latest = sent(&channex, &property, "/api/v1/availability")
        .pop()
        .unwrap();
    assert_eq!(on(&latest, place.day(10))["availability"], 0);
    assert_eq!(on(&latest, place.day(12))["availability"], 1);
}
