use std::collections::BTreeSet;

use serde_json::json;
use tokio::sync::Barrier;

use super::*;
use crate::bookings::{
    self, Booking, BookingService, CreateBookingInput, DetailStore, PostgresBookingStore,
};
use crate::calendars::{self, CalendarService, Feed, PostgresCalendarStore, Range, WebFetcher};
use crate::pricing::{Change, Dates, PostgresPricingStore, PricingService};
use crate::public_web;
use crate::third_party_integrations::repull::fake_repull::{FakePlace, FakeReservation};

const BASE_PRICE: i64 = 9_900;
const REPULL_PRICE: i64 = 12_550;

struct Stage {
    rows: Rows,
    fake: FakeRepull,
    link: Arc<Link>,
    syncer: Arc<Syncer>,
}

impl Stage {
    async fn unlinked() -> Option<Self> {
        let fake = FakeRepull::start().await;
        fake.world().first_place_id = unused_place_id();
        let client = client_of(&fake);
        let place_id = client.create_listing(&cabin()).await.unwrap();
        let place = client.active_properties().await.unwrap().remove(0);
        assert_eq!(place.id, place_id);
        let mut rows = Rows::titled(&place.name).await?;
        rows.place_id = place_id;
        let host = rows.host_id.to_string();
        let settings = lookup("true", KEY, &host, &fake.url);
        let link = Arc::new(Link::from_lookup(settings, &rows.pool).unwrap());
        let prices = Arc::new(PostgresPricingStore::new(rows.pool.clone()));
        let stage = Self {
            syncer: Arc::new(Syncer::new(link.clone(), prices)),
            link,
            rows,
            fake,
        };
        stage.publish(stage.rows.listing_id).await;
        stage.fake.world().calls.clear();
        Some(stage)
    }

    async fn linked() -> Option<Self> {
        let stage = Self::unlinked().await?;
        stage.link_place().await.expect("link and bring in");
        stage.fake.world().calls.clear();
        Some(stage)
    }

    async fn link_place(&self) -> Result<Place, Error> {
        let rows = &self.rows;
        self.syncer
            .link_place(rows.host_id, rows.listing_id, rows.place_id)
            .await
    }

    async fn publish(&self, listing_id: Uuid) {
        self.rows
            .run(
                "UPDATE app.listings SET status = 'published', nightly_price_cents = 9900 WHERE id = $1",
                listing_id,
            )
            .await;
    }

    async fn sync(&self) -> Result<Synced, Error> {
        self.syncer.sync_listing(self.rows.listing_id).await
    }

    async fn make_due(&self) {
        self.rows
            .run(
                "UPDATE app.repull_places SET checked_at = now() - interval '5 hours' WHERE listing_id = $1",
                self.rows.listing_id,
            )
            .await;
    }

    async fn sweep_when_due(&self) {
        self.make_due().await;
        self.syncer.sweep().await.expect("sweep");
    }

    fn at_repull(&self, change: impl FnOnce(&mut FakePlace)) {
        let mut world = self.fake.world();
        change(world.places.get_mut(&self.rows.place_id).unwrap());
    }

    fn booked_elsewhere(&self, from: u64, to: u64) {
        let reservation = FakeReservation::from_airbnb(self.rows.place_id, day(from), day(to));
        self.fake
            .world()
            .reservations
            .insert(unused_place_id(), reservation);
    }

    fn calls(&self) -> Vec<String> {
        let world = self.fake.world();
        world.calls.iter().map(|(call, _)| call.clone()).collect()
    }

    fn calendar_call(&self) -> String {
        format!("GET /v1/availability/{}", self.rows.place_id)
    }

    async fn closed_nights(&self) -> BTreeSet<NaiveDate> {
        let blocks = self.rows.repull_blocks().await;
        blocks
            .into_iter()
            .flat_map(|(from, to)| from.iter_days().take_while(move |night| *night < to))
            .collect()
    }

    async fn closed(&self, from: u64, to: u64) -> Vec<bool> {
        let closed = self.closed_nights().await;
        (from..to)
            .map(|ahead| closed.contains(&day(ahead)))
            .collect()
    }

    async fn prices(&self, from: u64, to: u64) -> Vec<i64> {
        let stay = Dates {
            from: day(from),
            to: day(to),
        };
        PricingService::new(Arc::new(PostgresPricingStore::new(self.rows.pool.clone())))
            .quote(self.rows.listing_id, stay)
            .await
            .expect("quote")
            .nights
            .into_iter()
            .map(|night| night.price_cents)
            .collect()
    }

    async fn request(&self, from: u64, to: u64) -> Result<Booking, bookings::Error> {
        let guest_id = testing::signed_up_account(&self.rows.pool).await;
        BookingService::new(Arc::new(PostgresBookingStore::new(self.rows.pool.clone())))
            .create_booking(
                guest_id,
                CreateBookingInput {
                    listing_id: self.rows.listing_id,
                    starts_on: day(from),
                    ends_on: day(to),
                    expected_total_cents: None,
                    can_take_payment: false,
                },
            )
            .await
    }

    async fn is_refused(&self, from: u64, to: u64) -> bool {
        match self.request(from, to).await {
            Err(bookings::Error::BookingOverlaps) => true,
            Ok(_) => false,
            Err(other) => panic!("refused for another reason: {other:?}"),
        }
    }

    async fn overview(&self) -> calendars::Overview {
        calendar_service(&self.rows.pool)
            .overview(self.rows.host_id, self.rows.listing_id)
            .await
            .expect("host calendar")
    }

    async fn everything_kept(&self) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT b::text FROM app.listing_calendar_blocks b WHERE b.listing_id = $1
             UNION ALL
             SELECT r::text FROM app.listing_night_rates r WHERE r.listing_id = $1
             UNION ALL
             SELECT p::text FROM app.repull_places p WHERE p.listing_id = $1
             ORDER BY 1",
        )
        .bind(self.rows.listing_id)
        .fetch_all(&self.rows.admin)
        .await
        .expect("read everything kept")
    }

    async fn dates_and_prices(&self) -> (Vec<(NaiveDate, NaiveDate)>, Vec<String>) {
        let rates = sqlx::query_scalar(
            "SELECT r::text FROM app.listing_night_rates r WHERE r.listing_id = $1 ORDER BY r.night",
        )
        .bind(self.rows.listing_id)
        .fetch_all(&self.rows.admin)
        .await
        .expect("read prices");
        (self.rows.repull_blocks().await, rates)
    }
}

fn calendar_service(pool: &PgPool) -> CalendarService {
    CalendarService::new(
        Arc::new(PostgresCalendarStore::new(pool.clone())),
        Arc::new(WebFetcher::new(
            public_web::Client::new(calendars::CALENDAR_FETCH_DEADLINE).unwrap(),
        )),
    )
}

#[tokio::test]
async fn story_a_a_place_comes_in_with_its_name_nightly_price_and_open_nights() {
    let Some(stage) = Stage::unlinked().await else {
        return;
    };
    assert_eq!(stage.prices(3, 4).await, [BASE_PRICE]);
    stage.at_repull(|place| {
        place.nights.get_mut(&day(3)).unwrap().price = 310.25;
        place.nights.get_mut(&day(5)).unwrap().open = false;
        place.nights.get_mut(&day(6)).unwrap().open = false;
        place.nights.remove(&day(9));
    });
    let place = stage.link_place().await.unwrap();
    assert_eq!(
        stage.calls(),
        [
            "GET /v1/properties".to_owned(),
            format!("GET /v1/listings/{}", stage.rows.place_id),
            stage.calendar_call()
        ]
    );

    let title: String = sqlx::query_scalar("SELECT title FROM app.listings WHERE id = $1")
        .bind(stage.rows.listing_id)
        .fetch_one(&stage.rows.admin)
        .await
        .unwrap();
    let there = stage.fake.world().places[&stage.rows.place_id].clone();
    assert_eq!((&title, &place.name), (&there.name, &there.name));

    let closed = stage.closed_nights().await;
    let mut compared = 0;
    for night in day(1).iter_days().take(500) {
        let open_there = there.nights.get(&night).is_some_and(|night| night.open);
        assert_eq!(!closed.contains(&night), open_there, "{night}");
        compared += usize::from(open_there);
    }
    assert_eq!(
        compared, 361,
        "364 nights ahead, less two closed, one missing"
    );
    for (from, to) in [(1, 91), (91, 181), (181, 271), (271, 361)] {
        let ours = stage.prices(from, to).await;
        for (ahead, price) in (from..to).zip(ours) {
            let night = there.nights.get(&day(ahead));
            let expected = night.map_or(BASE_PRICE, |night| (night.price * 100.0).round() as i64);
            assert_eq!(price, expected, "{ahead} days ahead");
        }
    }
    assert_eq!(stage.prices(3, 5).await, [31_025, REPULL_PRICE]);

    assert!(stage.is_refused(4, 6).await, "a closed night");
    assert!(stage.is_refused(8, 11).await, "a night Repull left out");
    assert!(stage.is_refused(364, 366).await, "past Repull's calendar");
    assert!(!stage.is_refused(10, 12).await, "open nights");
}

#[tokio::test]
async fn story_e_a_booking_made_at_repull_closes_our_calendar_and_guests_cannot_request_it() {
    let Some(stage) = Stage::linked().await else {
        return;
    };
    stage.booked_elsewhere(10, 13);
    assert_eq!(stage.closed(9, 14).await, [false; 5], "not known here yet");
    stage.sweep_when_due().await;
    assert_eq!(stage.closed(9, 14).await, [false, true, true, true, false]);
    assert!(stage.is_refused(12, 14).await);
    assert!(stage.is_refused(9, 11).await);
    assert!(!stage.is_refused(13, 15).await, "the checkout day is free");

    for reservation in stage.fake.world().reservations.values_mut() {
        reservation.status = "cancelled";
    }
    stage.sweep_when_due().await;
    assert!(!stage.is_refused(10, 13).await, "freed at Repull");
}

#[tokio::test]
async fn story_f_a_price_changed_at_repull_becomes_our_nightly_price() {
    let Some(stage) = Stage::linked().await else {
        return;
    };
    let before = stage.prices(20, 24).await;
    assert_eq!(before, [REPULL_PRICE; 4]);
    stage.at_repull(|place| {
        for ahead in 21..23 {
            place.nights.get_mut(&day(ahead)).unwrap().price = 199.99;
        }
    });
    assert_eq!(stage.prices(20, 24).await, before);
    stage.sweep_when_due().await;
    assert_eq!(
        stage.prices(20, 24).await,
        [REPULL_PRICE, 19_999, 19_999, REPULL_PRICE]
    );
}

#[tokio::test]
async fn our_own_sent_stay_is_not_a_block_and_the_host_can_still_approve_it() {
    let Some(stage) = Stage::linked().await else {
        return;
    };
    let store = &stage.rows.store;
    stage.booked_elsewhere(23, 25);
    let ours = stage.request(20, 23).await.unwrap();
    store.save_send(ours.id).await.unwrap();
    let send = stage.rows.claimed(ours.id).await;
    let there = stage
        .link
        .client
        .create_reservation(&stay(stage.rows.place_id, 20, 23), &send.send_key)
        .await
        .unwrap();
    let only_the_other = [false, false, false, false, true, true, false];
    assert_eq!(stage.sync().await.unwrap(), Synced::UpToDate);
    assert_eq!(stage.closed(19, 26).await, only_the_other, "still sending");
    store.record_sent(&send, there.id).await.unwrap();
    stage.sync().await.unwrap();
    assert_eq!(stage.closed(19, 26).await, only_the_other, "sent");

    PostgresBookingStore::new(stage.rows.pool.clone())
        .decide(
            stage.rows.host_id,
            ours.id,
            bookings::Status::Confirmed,
            "",
            Utc::now(),
        )
        .await
        .expect("a sync must not get in the way of an approval");

    stage
        .rows
        .run(
            "UPDATE app.bookings SET status = 'cancelled' WHERE id = $1",
            ours.id,
        )
        .await;
    stage.sync().await.unwrap();
    assert_eq!(
        stage.closed(19, 26).await,
        [false, true, true, true, true, true, false],
        "over here, but Repull still holds it"
    );
}

#[tokio::test]
async fn a_stay_sent_while_the_calendar_is_being_read_is_still_ours() {
    let Some(stage) = Stage::linked().await else {
        return;
    };
    let ours = stage.request(30, 32).await.unwrap();
    let gate = Arc::new(Barrier::new(2));
    stage.fake.world().held_at = Some(gate.clone());
    let (synced, ()) = tokio::join!(stage.sync(), async {
        gate.wait().await;
        stage.rows.store.save_send(ours.id).await.unwrap();
        stage.booked_elsewhere(30, 32);
        gate.wait().await;
    });
    assert_eq!(synced.unwrap(), Synced::UpToDate);
    assert_eq!(stage.closed(29, 33).await, [false; 4]);
}

#[tokio::test]
async fn host_and_calendar_link_dates_survive_and_repull_dates_have_their_own_label() {
    let Some(stage) = Stage::linked().await else {
        return;
    };
    stage.rows.block_as_host(range(40, 42)).await.unwrap();
    let feed = Feed {
        id: Uuid::new_v4(),
        name: "Other site".to_owned(),
        url: format!("https://other.test/{}.ics", Uuid::new_v4()),
        ..Feed::default()
    };
    let feed_dates = [Range {
        starts_on: day(50),
        ends_on: day(53),
    }];
    calendars::Store::add_feed(
        &PostgresCalendarStore::new(stage.rows.pool.clone()),
        stage.rows.host_id,
        stage.rows.listing_id,
        &feed,
        &feed_dates,
        Utc::now(),
    )
    .await
    .unwrap();
    let others = async || -> Vec<String> {
        sqlx::query_scalar(
            "SELECT b::text FROM app.listing_calendar_blocks b
             WHERE b.listing_id = $1 AND b.repull_place_id IS NULL ORDER BY b.starts_on",
        )
        .bind(stage.rows.listing_id)
        .fetch_all(&stage.rows.admin)
        .await
        .unwrap()
    };
    let before = others().await;
    assert_eq!(before.len(), 2);

    stage.booked_elsewhere(41, 51);
    stage.sync().await.unwrap();
    assert_eq!(others().await, before, "with dates that overlap");
    let shown: Vec<(String, String, bool)> = stage
        .overview()
        .await
        .blocks
        .into_iter()
        .filter(|block| (day(40).to_string()..day(60).to_string()).contains(&block.starts_on))
        .map(|block| (block.starts_on, block.feed_name, !block.id.is_empty()))
        .collect();
    assert_eq!(
        shown,
        [
            (day(40).to_string(), "Blocked by you".to_owned(), true),
            (
                day(41).to_string(),
                "Closed in your booking system".to_owned(),
                false
            ),
            (day(50).to_string(), "Other site".to_owned(), false),
        ]
    );
    let repull_block: Uuid = sqlx::query_scalar(
        "SELECT id FROM app.listing_calendar_blocks WHERE listing_id = $1 AND repull_place_id IS NOT NULL LIMIT 1",
    )
    .bind(stage.rows.listing_id)
    .fetch_one(&stage.rows.admin)
    .await
    .unwrap();
    let removed = calendar_service(&stage.rows.pool)
        .unblock(stage.rows.host_id, stage.rows.listing_id, repull_block)
        .await;
    assert!(matches!(removed, Err(calendars::Error::BlockNotFound)));

    stage.fake.world().reservations.clear();
    stage.sync().await.unwrap();
    assert_eq!(others().await, before, "after the Repull dates are gone");
    assert!(stage.is_refused(41, 43).await, "the host's own block holds");
    assert!(
        stage.is_refused(52, 54).await,
        "the other site's dates hold"
    );
}

#[tokio::test]
async fn two_syncs_at_once_make_one_call_and_change_nothing_the_second_time() {
    let Some(stage) = Stage::linked().await else {
        return;
    };
    stage.booked_elsewhere(10, 12);
    let gate = Arc::new(Barrier::new(2));
    stage.fake.world().held_at = Some(gate.clone());
    let (first, ()) = tokio::join!(stage.sync(), async {
        gate.wait().await;
        let before = stage.everything_kept().await;
        assert_eq!(stage.sync().await.unwrap(), Synced::NotClaimed);
        stage.syncer.sweep().await.unwrap();
        assert_eq!(stage.everything_kept().await, before);
        gate.wait().await;
    });
    assert_eq!(first.unwrap(), Synced::UpToDate);
    assert_eq!(stage.calls(), [stage.calendar_call()]);

    let settled = stage.dates_and_prices().await;
    assert_eq!(stage.closed(9, 13).await, [false, true, true, false]);
    stage.make_due().await;
    let (one, two) = tokio::join!(stage.syncer.sweep(), stage.syncer.sweep());
    one.unwrap();
    two.unwrap();
    assert_eq!(stage.calls().len(), 2, "two sweeps shared one call");
    assert_eq!(stage.dates_and_prices().await, settled);
}

#[tokio::test]
async fn each_place_costs_one_call_per_interval_and_a_call_limit_stops_the_sweep() {
    let Some(stage) = Stage::linked().await else {
        return;
    };
    let second = listing(&stage.rows.pool, stage.rows.host_id, "Second Cabin").await;
    stage.publish(second).await;
    let second_place = client_of(&stage.fake)
        .create_listing(&cabin())
        .await
        .unwrap();
    stage
        .syncer
        .link_place(stage.rows.host_id, second, second_place)
        .await
        .unwrap();
    stage.fake.world().calls.clear();
    stage.syncer.sweep().await.unwrap();
    assert!(stage.calls().is_empty(), "both were just checked");

    let both_due = async || {
        stage.make_due().await;
        stage
            .rows
            .run(
                "UPDATE app.repull_places SET checked_at = now() - interval '241 minutes' WHERE listing_id = $1",
                second,
            )
            .await;
    };
    both_due().await;
    stage.syncer.sweep().await.unwrap();
    stage.syncer.sweep().await.unwrap();
    let second_call = format!("GET /v1/availability/{second_place}");
    assert_eq!(stage.calls(), [stage.calendar_call(), second_call.clone()]);

    both_due().await;
    let kept = stage.dates_and_prices().await;
    stage.fake.world().calls.clear();
    let limited = json!({ "error": { "code": "monthly_limit_exceeded" } });
    stage.fake.world().plans.push_back(answers(429, limited));
    let stopped = stage.syncer.sweep().await;
    assert!(
        matches!(stopped, Err(Error::RateLimited { .. })),
        "{stopped:?}"
    );
    assert_eq!(
        stage.calls(),
        [stage.calendar_call()],
        "stopped at the first"
    );
    assert_eq!(
        stage.dates_and_prices().await,
        kept,
        "the last answer stays"
    );
    stage.syncer.sweep().await.unwrap();
    assert_eq!(stage.calls(), [stage.calendar_call(), second_call]);
}

#[tokio::test]
async fn an_inactive_place_is_closed_once_and_left_alone_until_asked_for() {
    let Some(stage) = Stage::linked().await else {
        return;
    };
    let ours = stage.request(20, 22).await.unwrap();
    stage.rows.store.save_send(ours.id).await.unwrap();
    stage.at_repull(|place| place.active = false);
    stage.sweep_when_due().await;
    assert_eq!(stage.calls(), [stage.calendar_call()]);
    assert_eq!(stage.closed(19, 23).await, [true, false, false, true]);
    assert!(stage.is_refused(100, 102).await);
    stage.sweep_when_due().await;
    assert_eq!(stage.calls().len(), 1, "no more calls while inactive");

    assert_eq!(stage.sync().await.unwrap(), Synced::PlaceInactive);
    stage.at_repull(|place| place.active = true);
    assert_eq!(stage.sync().await.unwrap(), Synced::UpToDate);
    assert!(!stage.is_refused(100, 102).await);
    let calls = stage.calls().len();
    stage.sweep_when_due().await;
    assert_eq!(stage.calls().len(), calls + 1, "back in the rounds");
}

#[tokio::test]
async fn nothing_is_asked_for_a_host_that_is_off_or_a_removed_listing() {
    let Some(stage) = Stage::linked().await else {
        return;
    };
    let kept = stage.dates_and_prices().await;
    let nobody = lookup("true", KEY, "", &stage.fake.url);
    let link = Arc::new(Link::from_lookup(nobody, &stage.rows.pool).unwrap());
    let prices = Arc::new(PostgresPricingStore::new(stage.rows.pool.clone()));
    let off = Syncer::new(link, prices);
    stage.make_due().await;
    off.sweep().await.unwrap();
    let asked = off.sync_listing(stage.rows.listing_id).await;
    assert!(matches!(asked, Err(Error::HostNotOn)), "{asked:?}");
    assert_eq!(stage.dates_and_prices().await, kept);

    stage
        .rows
        .run(
            "UPDATE app.listings SET archived_at = now() WHERE id = $1",
            stage.rows.listing_id,
        )
        .await;
    stage.sweep_when_due().await;
    assert_eq!(stage.sync().await.unwrap(), Synced::NotClaimed);
    assert!(stage.calls().is_empty());
}

#[tokio::test]
async fn only_an_active_dollar_place_of_a_listed_host_can_be_linked() {
    let Some(stage) = Stage::unlinked().await else {
        return;
    };
    let rows = &stage.rows;
    let link = async |host_id, place_id| {
        stage
            .syncer
            .link_place(host_id, rows.listing_id, place_id)
            .await
    };
    let stranger = testing::signed_up_account(&rows.pool).await;
    let outcome = link(stranger, rows.place_id).await;
    assert!(matches!(outcome, Err(Error::HostNotOn)), "{outcome:?}");
    assert!(stage.calls().is_empty());
    let outcome = link(rows.host_id, rows.place_id + 1).await;
    assert!(matches!(outcome, Err(Error::NotFound)), "{outcome:?}");
    stage.at_repull(|place| place.active = false);
    let outcome = link(rows.host_id, rows.place_id).await;
    assert!(matches!(outcome, Err(Error::NotFound)), "{outcome:?}");
    stage.at_repull(|place| {
        place.active = true;
        place.currency = "EUR";
    });
    let outcome = link(rows.host_id, rows.place_id).await;
    assert!(matches!(outcome, Err(Error::NotInDollars)), "{outcome:?}");
    stage.at_repull(|place| place.currency = "USD");
    rows.run(
        "UPDATE app.listings SET currency = 'EUR' WHERE id = $1",
        rows.listing_id,
    )
    .await;
    let outcome = link(rows.host_id, rows.place_id).await;
    assert!(
        matches!(outcome, Err(Error::NothingToChange)),
        "{outcome:?}"
    );
    assert_eq!(rows.store.place_of(rows.listing_id).await.unwrap(), None);
}

#[tokio::test]
async fn an_answer_in_another_currency_changes_nothing() {
    let Some(stage) = Stage::linked().await else {
        return;
    };
    let kept = stage.dates_and_prices().await;
    stage.at_repull(|place| {
        place.currency = "EUR";
        place.nights.get_mut(&day(10)).unwrap().price = 1.0;
    });
    let outcome = stage.sync().await;
    assert!(matches!(outcome, Err(Error::NotInDollars)), "{outcome:?}");
    assert_eq!(stage.dates_and_prices().await, kept);
    let problem: String =
        sqlx::query_scalar("SELECT last_error FROM app.repull_places WHERE listing_id = $1")
            .bind(stage.rows.listing_id)
            .fetch_one(&stage.rows.admin)
            .await
            .unwrap();
    assert!(problem.contains("US dollars"), "{problem}");
    stage.at_repull(|place| place.currency = "USD");
    assert_eq!(stage.sync().await.unwrap(), Synced::UpToDate);
    assert_eq!(stage.prices(10, 11).await, [100]);
}

#[tokio::test]
async fn an_open_night_without_a_usable_price_is_closed_and_keeps_its_old_price() {
    let Some(stage) = Stage::linked().await else {
        return;
    };
    stage.at_repull(|place| {
        place.nights.get_mut(&day(15)).unwrap().price = 0.0;
        place.nights.get_mut(&day(16)).unwrap().price = 200_000.0;
    });
    stage.sync().await.unwrap();
    assert_eq!(stage.closed(14, 18).await, [false, true, true, false]);
    assert_eq!(stage.prices(14, 18).await, [REPULL_PRICE; 4]);
}

#[tokio::test]
async fn a_minimum_stay_set_by_the_host_outlives_a_price_change() {
    let Some(stage) = Stage::linked().await else {
        return;
    };
    let pricing = PricingService::new(Arc::new(PostgresPricingStore::new(stage.rows.pool.clone())));
    let dates = Dates {
        from: day(60),
        to: day(62),
    };
    pricing
        .set_rates(
            stage.rows.host_id,
            stage.rows.listing_id,
            Change {
                dates,
                price_cents: Some(REPULL_PRICE),
                minimum_nights: Some(3),
            },
        )
        .await
        .unwrap();
    stage.at_repull(|place| place.nights.get_mut(&day(60)).unwrap().price = 180.0);
    stage.sync().await.unwrap();
    let rates = pricing
        .rates(stage.rows.host_id, stage.rows.listing_id, dates)
        .await
        .unwrap()
        .rates;
    let kept: Vec<_> = rates
        .iter()
        .map(|rate| (rate.price_cents, rate.minimum_nights))
        .collect();
    assert_eq!(
        kept,
        [(Some(18_000), Some(3)), (Some(REPULL_PRICE), Some(3))]
    );
}
