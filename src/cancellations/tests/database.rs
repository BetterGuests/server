use std::sync::Arc;

use chrono::{Days, NaiveDate, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use super::super::*;
use crate::availability::{PostgresAvailabilityStore, Store as _};
use crate::bookings::{self, BookingService, CreateBookingInput, PostgresBookingStore};
use crate::listings::{
    Address, Amenity, CreateListingInput, ListingService, ListingType, PostgresListingStore,
    PropertyType,
};
use crate::notifications::{EmailQueue, PostgresNotificationStore, TeamAlert, TeamAlertQueue};
use crate::{db, testing};

struct Silent;

impl Publisher for Silent {
    fn publish(&self, _: Uuid, _: &str, _: &Event) {}
}

pub(super) struct World {
    pub pool: PgPool,
    pub superuser: PgPool,
    pub host: Uuid,
    pub listing_id: Uuid,
    pub city: String,
    pub service: CancellationService,
    pub bookings: BookingService,
}

pub(super) fn later(days: u64) -> NaiveDate {
    Utc::now()
        .date_naive()
        .checked_add_days(Days::new(days))
        .unwrap()
}

impl World {
    pub async fn new() -> Option<World> {
        let pool = testing::pool().await?;
        let superuser = testing::superuser_pool().await?;
        let host = testing::signed_up_account(&pool).await;
        let city = format!("Phoenix {}", testing::unique_street_code());
        let listing_id = ListingService::new(Arc::new(PostgresListingStore::new(pool.clone())))
            .create_listing(
                host,
                CreateListingInput {
                    title: "Cancel House".to_owned(),
                    description: "A complete listing used by the cancellation integration test."
                        .to_owned(),
                    address: Address {
                        line1: format!("1 Cancel Way {}", testing::unique_street_code()),
                        city: city.clone(),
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
            .expect("create listing")
            .id;
        let world = World {
            service: CancellationService::new(
                Arc::new(PostgresCancellationStore::new(pool.clone())),
                Arc::new(Silent),
            ),
            bookings: BookingService::new(Arc::new(PostgresBookingStore::new(pool.clone()))),
            pool,
            superuser,
            host,
            listing_id,
            city,
        };
        world
            .update(
                "UPDATE app.listings SET status = 'published' WHERE id = $1",
                listing_id,
            )
            .await;
        Some(world)
    }

    pub async fn update(&self, statement: &'static str, id: Uuid) {
        sqlx::query(statement)
            .bind(id)
            .execute(&self.superuser)
            .await
            .unwrap_or_else(|error| panic!("{statement}: {error}"));
    }

    pub async fn account(&self) -> Uuid {
        testing::signed_up_account(&self.pool).await
    }

    pub async fn request(&self, guest: Uuid, starts_in: u64) -> Result<Uuid, bookings::Error> {
        let starts_on = later(starts_in);
        self.bookings
            .create_booking(
                guest,
                CreateBookingInput {
                    listing_id: self.listing_id,
                    starts_on,
                    ends_on: starts_on.checked_add_days(Days::new(2)).unwrap(),
                    expected_total_cents: None,
                    can_take_payment: false,
                },
            )
            .await
            .map(|booking| booking.id)
    }

    pub async fn book(&self, starts_in: u64, status: &str) -> (Uuid, Uuid) {
        let guest = self.account().await;
        let booking = self
            .request(guest, starts_in)
            .await
            .expect("create booking");
        if status == "confirmed" {
            self.update(
                "UPDATE app.bookings SET status = 'confirmed', decided_at = now() - interval '1 day' WHERE id = $1",
                booking,
            )
            .await;
        }
        (booking, guest)
    }

    pub async fn team(&self) -> (Uuid, String) {
        let team = self.account().await;
        let email = format!("{team}@example.test");
        sqlx::query("INSERT INTO app.admin_accounts (account_id, email) VALUES ($1, $2)")
            .bind(team)
            .bind(&email)
            .execute(&self.superuser)
            .await
            .unwrap();
        (team, email)
    }

    async fn start_stay_today(&self, booking: Uuid) {
        self.update(
            "UPDATE app.listings SET check_in_time = '00:00' WHERE id = $1",
            self.listing_id,
        )
        .await;
        self.update(
            "UPDATE app.bookings SET starts_on = (now() AT TIME ZONE 'America/New_York')::date, ends_on = CURRENT_DATE + 3 WHERE id = $1",
            booking,
        )
        .await;
    }

    async fn booked_ranges(&self) -> usize {
        PostgresAvailabilityStore::new(self.pool.clone())
            .booked_ranges(self.listing_id, Utc::now(), 50)
            .await
            .expect("booked ranges")
            .len()
    }
}

async fn queue_team_alerts(pool: &PgPool) -> Vec<TeamAlert> {
    PostgresNotificationStore::new(pool.clone())
        .queue_team_alerts()
        .await
        .expect("queue team alerts")
}

async fn alert_kinds(pool: &PgPool, account: Uuid) -> Vec<String> {
    queue_team_alerts(pool)
        .await
        .into_iter()
        .filter(|alert| alert.recipient == account)
        .map(|alert| alert.kind.as_str().to_owned())
        .collect()
}

#[tokio::test]
async fn a_guest_cancels_a_confirmed_stay_once() {
    let Some(world) = World::new().await else {
        return;
    };
    let (booking, guest) = world.book(2, "confirmed").await;

    let stranger = world.service.cancel(Uuid::new_v4(), booking).await;
    assert!(
        matches!(stranger, Err(Error::BookingNotFound)),
        "{stranger:?}"
    );
    let options = world.service.cancel(guest, booking).await.unwrap();
    assert_eq!(
        options.cancellation.map(|made| made.cancelled_by),
        Some(CancelledBy::Guest)
    );
    let again = world.service.cancel(guest, booking).await;
    assert!(matches!(again, Err(Error::NotCancellable)), "{again:?}");
}

#[tokio::test]
async fn three_host_cancellations_pause_the_listing_and_keep_the_dates_blocked() {
    let Some(world) = World::new().await else {
        return;
    };
    for (index, starts_in) in [10, 20, 30].into_iter().enumerate() {
        let (booking, _) = world.book(starts_in, "confirmed").await;
        world.service.cancel(world.host, booking).await.unwrap();
        if index == 0 {
            let rebooked = world.request(world.account().await, starts_in).await;
            assert!(
                matches!(rebooked, Err(bookings::Error::BookingOverlaps)),
                "{rebooked:?}"
            );
            assert_eq!(world.booked_ranges().await, 1);
        }
    }
    let outcome = world.request(world.account().await, 60).await;
    assert!(
        matches!(outcome, Err(bookings::Error::ListingPaused)),
        "{outcome:?}"
    );
}

#[tokio::test]
async fn an_unanswered_request_expires_after_twelve_hours() {
    let Some(world) = World::new().await else {
        return;
    };
    let (stale, guest) = world.book(10, "requested").await;
    let (fresh, fresh_guest) = world.book(20, "requested").await;
    world
        .update(
            "UPDATE app.bookings SET created_at = now() - interval '13 hours' WHERE id = $1",
            stale,
        )
        .await;

    world.service.expire_requests().await.unwrap();

    let expired = world.service.options(guest, stale).await.unwrap();
    assert_eq!(
        expired.cancellation.map(|made| made.cancelled_by),
        Some(CancelledBy::Expired)
    );
    let open = world.service.options(fresh_guest, fresh).await.unwrap();
    assert!(open.cancellation.is_none(), "{open:?}");
}

#[tokio::test]
async fn only_the_team_decides_a_problem_report() {
    let Some(world) = World::new().await else {
        return;
    };
    let (booking, guest) = world.book(1, "confirmed").await;
    world.start_stay_today(booking).await;

    world
        .service
        .report(guest, booking, "The door code does not work")
        .await
        .unwrap();
    for account in [guest, world.host] {
        let decided = world
            .service
            .resolve(account, booking, Decision::default())
            .await;
        assert!(matches!(decided, Err(Error::NotAdmin)), "{decided:?}");
    }
    let mut tx = db::user_tx(&world.pool, guest).await.unwrap();
    let tampered = sqlx::query(
        "UPDATE app.stay_reports SET status = 'resolved', resolved_by = $2, resolved_at = now() WHERE booking_id = $1",
    )
    .bind(booking)
    .bind(guest)
    .execute(&mut *tx)
    .await;
    if let Ok(done) = tampered {
        assert_eq!(done.rows_affected(), 0, "guest changed the report");
    }
    drop(tx);

    let (team, _) = world.team().await;
    let report = world
        .service
        .resolve(
            team,
            booking,
            Decision {
                note: "Locked out for two hours".to_owned(),
            },
        )
        .await
        .unwrap();
    assert_eq!(report.status, ReportStatus::Resolved);
    let options = world.service.options(guest, booking).await.unwrap();
    assert_eq!(
        options.report.map(|report| report.note),
        Some("Locked out for two hours".to_owned())
    );
}

#[tokio::test]
async fn the_team_pauses_and_reopens_a_listing_and_everyone_is_told() {
    let Some(world) = World::new().await else {
        return;
    };
    let _queue = testing::TEAM_ALERT_QUEUE.lock().await;
    let (team, team_email) = world.team().await;
    let reason = format!("Safety check {}", testing::unique_street_code());

    let by_host = world
        .service
        .pause_listing(world.host, world.listing_id, "Mine")
        .await;
    assert!(matches!(by_host, Err(Error::NotAdmin)), "{by_host:?}");
    world
        .service
        .pause_listing(team, world.listing_id, &reason)
        .await
        .unwrap();
    let twice = world
        .service
        .pause_listing(team, world.listing_id, "Again")
        .await;
    assert!(matches!(twice, Err(Error::AlreadyPaused)), "{twice:?}");
    let booked = world.request(world.account().await, 40).await;
    assert!(
        matches!(booked, Err(bookings::Error::ListingPaused)),
        "{booked:?}"
    );
    let alerts = queue_team_alerts(&world.pool).await;
    let told = |account: Uuid| {
        alerts
            .iter()
            .filter(|alert| alert.recipient == account && alert.body.contains(&reason))
            .count()
    };
    assert_eq!((told(world.host), told(team)), (1, 1));
    assert!(
        alert_kinds(&world.pool, world.host).await.is_empty(),
        "told twice"
    );

    world
        .update(
            "UPDATE app.notifications SET created_at = now() - interval '71 hours' WHERE account_id = $1",
            team,
        )
        .await;

    let inbox = PostgresNotificationStore::new(world.pool.clone());
    let waiting = inbox.awaiting_email(200, true).await.unwrap();
    let team_mail = waiting
        .iter()
        .rfind(|item| item.account_id == team)
        .expect("team mail");
    assert!(team_mail.for_team);
    assert_eq!(team_mail.team_email, team_email);
    inbox
        .record_email_attempt(team_mail.notification_id, true)
        .await
        .unwrap();
    let after = inbox.awaiting_email(200, true).await.unwrap();
    assert!(
        after
            .iter()
            .all(|item| item.notification_id != team_mail.notification_id),
        "a delivered email is still waiting"
    );

    let mut tx = db::user_tx(&world.pool, world.host).await.unwrap();
    let lifted = sqlx::query(
        "UPDATE app.listing_suspensions SET lifted_at = now(), lifted_by = $2 WHERE listing_id = $1",
    )
    .bind(world.listing_id)
    .bind(world.host)
    .execute(&mut *tx)
    .await;
    if let Ok(done) = lifted {
        assert_eq!(done.rows_affected(), 0, "the host lifted the pause");
    }
    drop(tx);

    let listed = world.service.admin_listings(team).await.unwrap();
    let ours = listed
        .iter()
        .find(|item| item.listing_id == world.listing_id)
        .expect("listed");
    assert!(ours.paused, "{ours:?}");
    assert_eq!(ours.reason, reason);
    world
        .service
        .unpause_listing(team, world.listing_id)
        .await
        .unwrap();
    assert_eq!(
        alert_kinds(&world.pool, world.host).await,
        ["listing_unpaused"]
    );
    world
        .request(world.account().await, 50)
        .await
        .expect("a reopened listing takes a booking");

    for starts_in in [10, 20, 30] {
        let (booking, _) = world.book(starts_in, "confirmed").await;
        world.service.cancel(world.host, booking).await.unwrap();
    }
    let paused_again = world.request(world.account().await, 70).await;
    assert!(
        matches!(paused_again, Err(bookings::Error::ListingPaused)),
        "{paused_again:?}"
    );
}

#[tokio::test]
async fn old_open_reports_are_not_announced_when_alerts_start() {
    let Some(world) = World::new().await else {
        return;
    };
    let _queue = testing::TEAM_ALERT_QUEUE.lock().await;
    let (booking, guest) = world.book(1, "confirmed").await;
    world.start_stay_today(booking).await;
    world
        .service
        .report(guest, booking, "The heater is broken")
        .await
        .unwrap();
    world
        .update(
            "UPDATE app.stay_reports SET created_at = now() - interval '10 days' WHERE booking_id = $1",
            booking,
        )
        .await;

    assert!(
        alert_kinds(&world.pool, guest).await.is_empty(),
        "a report filed days ago must not trigger a new email"
    );
    world
        .update(
            "UPDATE app.stay_reports SET created_at = now() WHERE booking_id = $1",
            booking,
        )
        .await;
    assert!(
        !alert_kinds(&world.pool, guest).await.is_empty(),
        "a fresh report must still be acknowledged"
    );
}

#[tokio::test]
async fn only_the_team_sees_listings_ranked_by_recent_bookings() {
    let Some(world) = World::new().await else {
        return;
    };
    let (team, _) = world.team().await;
    world.book(10, "confirmed").await;
    world.book(20, "confirmed").await;
    world.book(30, "pending").await;

    let by_host = world.service.popular_listings(world.host, &[]).await;
    assert!(matches!(by_host, Err(Error::NotAdmin)), "{by_host:?}");

    let everywhere = world.service.popular_listings(team, &[]).await.unwrap();
    assert!(
        everywhere.is_sorted_by(|left, right| left.bookings >= right.bookings),
        "{everywhere:?}"
    );
    let cities = [world.city.clone()];
    let ranked = world.service.popular_listings(team, &cities).await.unwrap();
    assert_eq!(
        ranked
            .first()
            .map(|listing| (listing.listing_id, listing.bookings)),
        Some((world.listing_id, 2)),
        "{ranked:?}"
    );

    let stranger = PostgresCancellationStore::new(world.pool.clone())
        .popular_listings(Uuid::new_v4(), Utc::now() - POPULARITY_PERIOD, &[], 10)
        .await
        .unwrap();
    assert!(
        stranger.iter().all(|listing| listing.bookings == 0),
        "a non-admin counted other people's bookings: {stranger:?}"
    );
}

#[tokio::test]
async fn popular_listings_narrow_to_the_cities_on_the_globe() {
    let Some(world) = World::new().await else {
        return;
    };
    let (team, _) = world.team().await;

    let asked = [format!(" {} ", world.city.to_uppercase())];
    let inside = world.service.popular_listings(team, &asked).await.unwrap();
    assert_eq!(
        inside
            .iter()
            .map(|listing| listing.listing_id)
            .collect::<Vec<_>>(),
        [world.listing_id]
    );

    let elsewhere = world
        .service
        .popular_listings(team, &[format!("reykjavik {}", Uuid::new_v4())])
        .await
        .unwrap();
    assert!(elsewhere.is_empty(), "{elsewhere:?}");
}
