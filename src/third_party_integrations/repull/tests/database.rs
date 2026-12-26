mod events;
mod hospitable;
mod sends;
mod sync;

use std::sync::Arc;

use chrono::TimeDelta;
use sqlx::PgPool;

use super::*;
use crate::listings::{
    Address, Amenity, CreateListingInput, ListingService, ListingType, PostgresListingStore,
    PropertyType,
};
use crate::{db, testing};

pub struct Rows {
    pub pool: PgPool,
    pub admin: PgPool,
    pub store: PostgresStore,
    pub host_id: Uuid,
    pub guest_id: Uuid,
    pub listing_id: Uuid,
    pub place_id: i64,
}

fn unused_place_id() -> i64 {
    i64::from(Uuid::new_v4().as_fields().0) + 1
}

fn range(from: u64, to: u64) -> DateRange {
    DateRange {
        starts_on: day(from),
        ends_on: day(to),
    }
}

async fn listing(pool: &PgPool, host_id: Uuid, title: &str) -> Uuid {
    ListingService::new(Arc::new(PostgresListingStore::new(pool.clone())))
        .create_listing(
            host_id,
            CreateListingInput {
                title: title.to_owned(),
                description: "A complete listing used by the Repull tests.".to_owned(),
                address: Address {
                    line1: format!("1 Repull Way {}", testing::unique_street_code()),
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
        .expect("create listing")
        .id
}

impl Rows {
    async fn unlinked() -> Option<Self> {
        Self::titled("Repull House").await
    }

    async fn titled(title: &str) -> Option<Self> {
        let pool = testing::pool().await?;
        let admin = testing::superuser_pool().await?;
        let host_id = testing::signed_up_account(&pool).await;
        let guest_id = testing::signed_up_account(&pool).await;
        let listing_id = listing(&pool, host_id, title).await;
        Some(Self {
            store: PostgresStore::new(pool.clone()),
            pool,
            admin,
            host_id,
            guest_id,
            listing_id,
            place_id: unused_place_id(),
        })
    }

    pub async fn start() -> Option<Self> {
        let rows = Self::unlinked().await?;
        rows.store
            .link_place(rows.host_id, rows.listing_id, rows.place_id, false)
            .await
            .expect("link the place");
        Some(rows)
    }

    pub async fn booking(&self, status: &str, dates: DateRange) -> Uuid {
        let booking_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO app.bookings (id, listing_id, guest_id, status, starts_on, ends_on)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(booking_id)
        .bind(self.listing_id)
        .bind(self.guest_id)
        .bind(status)
        .bind(dates.starts_on)
        .bind(dates.ends_on)
        .execute(&self.admin)
        .await
        .expect("insert booking");
        booking_id
    }

    async fn run(&self, statement: &'static str, id: Uuid) {
        let changed = sqlx::query(statement)
            .bind(id)
            .execute(&self.admin)
            .await
            .expect(statement);
        assert_eq!(changed.rows_affected(), 1, "{statement}");
    }

    async fn claimed(&self, booking_id: Uuid) -> ClaimedSend {
        match self.store.claim_send(booking_id).await.expect("claim") {
            SendClaim::Yes(send) => *send,
            other => panic!("not claimed: {other:?}"),
        }
    }

    async fn is_due(&self, booking_id: Uuid) -> bool {
        let due = self.store.sends_due(500).await.expect("sends due");
        due.contains(&booking_id)
    }

    async fn repull_blocks(&self) -> Vec<(NaiveDate, NaiveDate)> {
        sqlx::query_as(
            "SELECT starts_on, ends_on FROM app.listing_calendar_blocks
             WHERE listing_id = $1 AND repull_place_id IS NOT NULL ORDER BY starts_on",
        )
        .bind(self.listing_id)
        .fetch_all(&self.admin)
        .await
        .expect("read blocks")
    }

    async fn block_as_host(&self, dates: DateRange) -> Result<(), sqlx::Error> {
        let mut tx = db::user_tx(&self.pool, self.host_id).await?;
        sqlx::query(
            "INSERT INTO app.listing_calendar_blocks (id, listing_id, host_id, starts_on, ends_on)
             VALUES (gen_random_uuid(), $1, $2, $3, $4)",
        )
        .bind(self.listing_id)
        .bind(self.host_id)
        .bind(dates.starts_on)
        .bind(dates.ends_on)
        .execute(&mut *tx)
        .await?;
        tx.commit().await
    }
}

#[tokio::test]
async fn a_host_links_their_own_listing_to_one_place() {
    let Some(rows) = Rows::unlinked().await else {
        return;
    };
    let stranger = testing::signed_up_account(&rows.pool).await;
    let link = async |host_id, listing_id, place_id| {
        rows.store
            .link_place(host_id, listing_id, place_id, false)
            .await
    };
    let theirs = link(stranger, rows.listing_id, rows.place_id).await;
    assert!(matches!(theirs, Err(Error::NothingToChange)), "{theirs:?}");
    assert_eq!(rows.store.place_of(rows.listing_id).await.unwrap(), None);

    link(rows.host_id, rows.listing_id, rows.place_id)
        .await
        .unwrap();
    link(rows.host_id, rows.listing_id, rows.place_id)
        .await
        .unwrap();
    let other_place = link(rows.host_id, rows.listing_id, unused_place_id()).await;
    assert!(matches!(other_place, Err(Error::NothingToChange)));
    let second = listing(&rows.pool, rows.host_id, "Second House").await;
    let shared = link(rows.host_id, second, rows.place_id).await;
    assert!(
        matches!(shared, Err(Error::PlaceAlreadyLinked)),
        "{shared:?}"
    );
    assert_eq!(
        rows.store.place_of(rows.listing_id).await.unwrap(),
        Some(LinkedPlace {
            host_id: rows.host_id,
            place_id: rows.place_id
        })
    );
}

#[tokio::test]
async fn a_calendar_check_is_held_by_one_worker_and_waits_its_turn() {
    let Some(rows) = Rows::start().await else {
        return;
    };
    let due = async |minutes| {
        let since = Utc::now() - TimeDelta::minutes(minutes);
        let claimed = rows.store.claim_due_places(since, 100).await.unwrap();
        claimed
            .into_iter()
            .find(|place| place.listing_id == rows.listing_id)
    };
    let place = due(5).await.expect("never checked, so due");
    assert_eq!(
        (place.host_id, place.place_id),
        (rows.host_id, rows.place_id)
    );
    assert_eq!(rows.store.claim_place(rows.listing_id).await.unwrap(), None);
    rows.store
        .record_sync_failure(&place, "busy")
        .await
        .unwrap();
    assert_eq!(due(5).await, None, "checked a moment ago");
    let asked_for = rows.store.claim_place(rows.listing_id).await.unwrap();
    assert!(asked_for.is_some());
    rows.run(
        "UPDATE app.repull_places SET leased_until = now() - interval '1 second' WHERE listing_id = $1",
        rows.listing_id,
    )
    .await;
    let taken_over = rows.store.claim_place(rows.listing_id).await.unwrap();
    assert!(taken_over.is_some());
    let late = rows
        .store
        .replace_blocks(&asked_for.unwrap(), &[range(1, 2)])
        .await;
    assert!(matches!(late, Err(Error::MovedOn)), "{late:?}");
    assert!(rows.repull_blocks().await.is_empty());
}

#[tokio::test]
async fn a_calendar_check_swaps_only_the_repull_dates() {
    let Some(rows) = Rows::start().await else {
        return;
    };
    rows.block_as_host(range(50, 52)).await.unwrap();
    for closed in [
        vec![range(10, 12), range(20, 21)],
        vec![range(11, 14)],
        Vec::new(),
    ] {
        let place = rows
            .store
            .claim_place(rows.listing_id)
            .await
            .unwrap()
            .expect("free to check");
        rows.store.replace_blocks(&place, &closed).await.unwrap();
        let expected: Vec<_> = closed
            .iter()
            .map(|dates| (dates.starts_on, dates.ends_on))
            .collect();
        assert_eq!(rows.repull_blocks().await, expected);
    }
    let host_blocks: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM app.listing_calendar_blocks WHERE listing_id = $1 AND repull_place_id IS NULL",
    )
    .bind(rows.listing_id)
    .fetch_one(&rows.admin)
    .await
    .unwrap();
    assert_eq!(host_blocks, 1);
}

#[tokio::test]
async fn repull_dates_are_booked_but_never_exported_or_changed_by_the_host() {
    let Some(rows) = Rows::start().await else {
        return;
    };
    rows.booking("confirmed", range(10, 12)).await;
    let place = rows.store.claim_place(rows.listing_id).await.unwrap();
    rows.store
        .replace_blocks(&place.unwrap(), &[range(10, 12), range(20, 22)])
        .await
        .expect("Repull may close nights our own booking holds");
    rows.run(
        "UPDATE app.listings SET status = 'published' WHERE id = $1",
        rows.listing_id,
    )
    .await;
    let booked: Vec<(NaiveDate, NaiveDate)> = sqlx::query_as(
        "SELECT starts_on, ends_on FROM app.listing_booked_dates($1, current_date, 10)",
    )
    .bind(rows.listing_id)
    .fetch_all(&rows.pool)
    .await
    .unwrap();
    assert!(booked.contains(&(day(20), day(22))), "{booked:?}");
    rows.block_as_host(range(21, 23))
        .await
        .expect("a host may block dates Repull also closed");

    let token = Uuid::new_v4().simple().to_string().repeat(2);
    let mut tx = db::user_tx(&rows.pool, rows.host_id).await.unwrap();
    sqlx::query(
        "INSERT INTO app.listing_calendar_links (listing_id, host_id, token) VALUES ($1, $2, $3)",
    )
    .bind(rows.listing_id)
    .bind(rows.host_id)
    .bind(&token)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let exported: Vec<(NaiveDate, NaiveDate)> =
        sqlx::query_as("SELECT starts_on, ends_on FROM app.calendar_export($1, current_date)")
            .bind(&token)
            .fetch_all(&rows.pool)
            .await
            .unwrap();
    assert_eq!(exported, [(day(10), day(12)), (day(21), day(23))]);

    let mut tx = db::user_tx(&rows.pool, rows.host_id).await.unwrap();
    let removed = sqlx::query(
        "DELETE FROM app.listing_calendar_blocks WHERE listing_id = $1 AND repull_place_id IS NOT NULL",
    )
    .bind(rows.listing_id)
    .execute(&mut *tx)
    .await
    .unwrap();
    assert_eq!(removed.rows_affected(), 0);
    let forged = sqlx::query(
        "INSERT INTO app.listing_calendar_blocks (id, listing_id, host_id, starts_on, ends_on, repull_place_id)
         VALUES (gen_random_uuid(), $1, $2, current_date, current_date + 1, $3)",
    )
    .bind(rows.listing_id)
    .bind(rows.host_id)
    .bind(rows.place_id)
    .execute(&mut *tx)
    .await
    .expect_err("only the calendar check writes Repull dates");
    assert_eq!(db::error_code(&forged).as_deref(), Some("42501"));
}

#[tokio::test]
async fn a_booking_is_sent_once_and_cancelled_once() {
    let Some(rows) = Rows::start().await else {
        return;
    };
    let booking_id = rows.booking("requested", range(30, 33)).await;
    assert_eq!(
        rows.store.claim_send(booking_id).await.unwrap(),
        SendClaim::NeverSaved
    );
    rows.store.save_send(booking_id).await.unwrap();
    rows.store.save_send(booking_id).await.unwrap();
    let send = rows.claimed(booking_id).await;
    assert_eq!(send.state, SendState::Sending);
    assert_eq!(send.place_id, rows.place_id);
    assert_eq!(send.send_key, format!("repull-booking-{booking_id}-1"));
    assert_eq!(send.dates, range(30, 33));
    assert_eq!(send.booking_status, "requested");
    assert_eq!(
        (send.listing_id, send.guest_id),
        (rows.listing_id, rows.guest_id)
    );
    assert_eq!(send.asked_at, None);
    assert!(!send.key_expired && !send.cancel_due && !send.surely_made);
    assert_eq!(
        rows.store.claim_send(booking_id).await.unwrap(),
        SendClaim::Busy
    );
    assert!(!rows.is_due(booking_id).await, "someone is working on it");
    assert_eq!(
        rows.store.own_stays(rows.listing_id).await.unwrap(),
        [range(30, 33)]
    );

    let reservation_id = unused_place_id();
    rows.store.record_sent(&send, reservation_id).await.unwrap();
    rows.store.record_sent(&send, reservation_id).await.unwrap();
    let other = rows.store.record_sent(&send, reservation_id + 1).await;
    assert!(matches!(other, Err(Error::MovedOn)), "{other:?}");
    assert!(!rows.is_due(booking_id).await, "sent, nothing left to do");

    assert!(rows.store.ask_cancel(booking_id).await.unwrap());
    assert!(rows.is_due(booking_id).await);
    assert!(
        rows.store
            .own_stays(rows.listing_id)
            .await
            .unwrap()
            .is_empty()
    );
    let send = rows.claimed(booking_id).await;
    assert_eq!(
        (send.state, send.reservation_id, send.cancel_due),
        (SendState::Sent, Some(reservation_id), true)
    );
    rows.store.record_cancelled(&send).await.unwrap();
    rows.store.record_cancelled(&send).await.unwrap();
    assert!(!rows.store.ask_cancel(booking_id).await.unwrap());
    assert!(!rows.is_due(booking_id).await);
}

#[tokio::test]
async fn a_stuck_send_waits_before_its_next_try_and_keeps_its_key_for_a_day() {
    let Some(rows) = Rows::start().await else {
        return;
    };
    let booking_id = rows.booking("requested", range(30, 33)).await;
    rows.store.save_send(booking_id).await.unwrap();
    assert!(
        !rows.is_due(booking_id).await,
        "the host is approving right now"
    );
    rows.run(
        "UPDATE app.repull_sends SET wanted_at = now() - interval '6 minutes' WHERE booking_id = $1",
        booking_id,
    )
    .await;
    assert!(rows.is_due(booking_id).await, "the approval was abandoned");
    let first = rows.claimed(booking_id).await;
    rows.store.mark_asked(&first).await.unwrap();
    let early = rows.store.renew_key(&first).await;
    assert!(matches!(early, Err(Error::MovedOn)), "{early:?}");
    rows.store
        .try_again_later(&first, "no clear answer")
        .await
        .unwrap();
    assert!(!rows.is_due(booking_id).await, "waiting a minute");

    let second = rows.claimed(booking_id).await;
    assert_eq!(second.send_key, first.send_key);
    assert!(second.asked_at.is_some() && !second.asked_long_ago);
    let too_soon = rows.store.ask_cancel(booking_id).await;
    assert!(too_soon.unwrap());
    let too_soon = rows.store.drop_send(&second).await;
    assert!(matches!(too_soon, Err(Error::MovedOn)), "{too_soon:?}");
    rows.run(
        "UPDATE app.repull_sends SET cancel_due_at = NULL WHERE booking_id = $1",
        booking_id,
    )
    .await;
    let late = rows.store.record_sent(&first, 1).await;
    assert!(matches!(late, Err(Error::MovedOn)), "{late:?}");
    rows.store
        .try_again_later(&second, "no clear answer")
        .await
        .unwrap();
    rows.run(
        "UPDATE app.repull_sends SET key_made_at = now() - interval '24 hours', retry_at = now() WHERE booking_id = $1",
        booking_id,
    )
    .await;
    assert!(rows.is_due(booking_id).await);
    let third = rows.claimed(booking_id).await;
    assert!(third.key_expired);
    let old_key = rows.store.mark_asked(&third).await;
    assert!(matches!(old_key, Err(Error::MovedOn)), "{old_key:?}");
    let renewed = rows.store.renew_key(&third).await.unwrap();
    assert_eq!(renewed, format!("repull-booking-{booking_id}-2"));
}

#[tokio::test]
async fn a_refused_send_is_finished_and_ends_the_request() {
    let Some(rows) = Rows::start().await else {
        return;
    };
    let booking_id = rows.booking("requested", range(30, 33)).await;
    rows.store.save_send(booking_id).await.unwrap();
    let send = rows.claimed(booking_id).await;
    rows.store
        .record_refused(&send, "dates taken")
        .await
        .unwrap();
    rows.store
        .record_refused(&send, "dates taken")
        .await
        .unwrap();
    assert!(!rows.store.ask_cancel(booking_id).await.unwrap());
    assert!(!rows.is_due(booking_id).await);
    assert!(
        rows.store
            .own_stays(rows.listing_id)
            .await
            .unwrap()
            .is_empty()
    );
    let ended: (String, String) = sqlx::query_as(
        "SELECT b.status, c.cancelled_by FROM app.bookings b
         JOIN app.booking_cancellations c ON c.booking_id = b.id WHERE b.id = $1",
    )
    .bind(booking_id)
    .fetch_one(&rows.admin)
    .await
    .unwrap();
    assert_eq!(ended, ("cancelled".to_owned(), "dates_taken".to_owned()));
}

#[tokio::test]
async fn a_sent_booking_that_ends_here_is_due_to_be_cancelled_there() {
    let Some(rows) = Rows::start().await else {
        return;
    };
    let booking_id = rows.booking("requested", range(30, 33)).await;
    rows.store.save_send(booking_id).await.unwrap();
    let send = rows.claimed(booking_id).await;
    rows.store
        .record_sent(&send, unused_place_id())
        .await
        .unwrap();
    assert!(!rows.is_due(booking_id).await);
    rows.run(
        "UPDATE app.bookings SET status = 'declined' WHERE id = $1",
        booking_id,
    )
    .await;
    assert!(rows.is_due(booking_id).await);
}

#[tokio::test]
async fn a_change_that_matches_no_row_raises_an_error() {
    let Some(rows) = Rows::start().await else {
        return;
    };
    let booking_id = rows.booking("requested", range(30, 33)).await;
    rows.store.save_send(booking_id).await.unwrap();
    let held = rows.claimed(booking_id).await;
    let place = rows.store.claim_place(rows.listing_id).await.unwrap();
    let wrong_place = ClaimedPlace {
        lease: Uuid::new_v4(),
        ..place.unwrap()
    };
    let wrong = ClaimedSend {
        lease: Uuid::new_v4(),
        ..held
    };
    let store = &rows.store;
    for (name, outcome) in [
        (
            "replace blocks",
            store.replace_blocks(&wrong_place, &[]).await,
        ),
        (
            "sync failure",
            store.record_sync_failure(&wrong_place, "").await,
        ),
        ("renew key", store.renew_key(&wrong).await.map(drop)),
        ("asked", store.mark_asked(&wrong).await),
        ("not asked", store.take_back_ask(&wrong, None).await),
        ("surely made", store.mark_surely_made(&wrong).await),
        ("dropped", store.drop_send(&wrong).await),
        ("sent", store.record_sent(&wrong, 1).await),
        ("refused", store.record_refused(&wrong, "").await),
        ("cancelled", store.record_cancelled(&wrong).await),
        ("try later", store.try_again_later(&wrong, "").await),
    ] {
        assert!(
            matches!(outcome, Err(Error::MovedOn)),
            "{name}: {outcome:?}"
        );
    }
    let already_confirmed = rows.booking("confirmed", range(40, 42)).await;
    for (name, outcome) in [
        ("unknown booking", store.save_send(Uuid::new_v4()).await),
        ("not a request", store.save_send(already_confirmed).await),
        (
            "never sent",
            store.ask_cancel(already_confirmed).await.map(drop),
        ),
        ("not linked", store.ask_sync(Uuid::new_v4()).await),
    ] {
        assert!(
            matches!(outcome, Err(Error::NothingToChange)),
            "{name}: {outcome:?}"
        );
    }
}

#[tokio::test]
async fn people_see_only_their_own_link_and_no_send_records() {
    let Some(rows) = Rows::start().await else {
        return;
    };
    for (account_id, seen) in [(rows.host_id, 1), (rows.guest_id, 0)] {
        let mut tx = db::user_tx(&rows.pool, account_id).await.unwrap();
        let links: i64 =
            sqlx::query_scalar("SELECT count(*) FROM app.repull_places WHERE listing_id = $1")
                .bind(rows.listing_id)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        assert_eq!(links, seen);
        for forbidden in [
            "UPDATE app.repull_places SET place_id = 1",
            "DELETE FROM app.repull_places",
            "SELECT count(*) FROM app.repull_sends",
            "DELETE FROM app.repull_sends",
            "SELECT count(*) FROM app.repull_events",
            "DELETE FROM app.repull_events",
        ] {
            let mut tx = db::user_tx(&rows.pool, account_id).await.unwrap();
            let refused = sqlx::query(forbidden)
                .execute(&mut *tx)
                .await
                .expect_err(forbidden);
            assert_eq!(
                db::error_code(&refused).as_deref(),
                Some("42501"),
                "{forbidden}"
            );
        }
    }
}
