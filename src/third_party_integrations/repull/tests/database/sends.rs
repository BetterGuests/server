use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::sync::Barrier;

use super::*;
use crate::bookings::{self, BookingService, BookingSystem, Detail, Reserved};
use crate::calendars::{self, Feed, PostgresCalendarStore, Range};
use crate::cancellations::{
    self, CancellationService, HOST_CANCELLATION_PERIOD, PostgresCancellationStore,
};
use crate::direct_checkout::GuestContacts;
use crate::guest_payments::tests::fakes::{CaptureAnswer, STAY_CENTS, Setup};
use crate::logging::captured::Captured;
use crate::notifications::{self, JourneyService, PostgresNotificationStore};
use crate::pricing::PostgresPricingStore;
use crate::site_bookings;
use crate::third_party_integrations::pms::GuestDetails;
use crate::third_party_integrations::repull::fake_repull::{FakePlace, FakeReservation};

pub const ASK: &str = "POST /v1/reservations";
const LOOK: &str = "GET /v1/reservations";
const CANCEL: &str = "/cancel";

struct Contacts;

#[async_trait]
impl GuestContacts for Contacts {
    async fn contact(&self, account_id: Uuid) -> anyhow::Result<GuestDetails> {
        Ok(GuestDetails {
            first_name: "Maria".to_owned(),
            last_name: "Stone".to_owned(),
            email: format!("{account_id}@example.com"),
            phone: String::new(),
        })
    }
}

struct Quiet;

impl notifications::Publisher for Quiet {
    fn publish(&self, _: Uuid, _: &str, _: &notifications::Event) {}
}

pub struct Desk {
    pub setup: Setup,
    pub fake: FakeRepull,
    pub link: Arc<Link>,
    pub syncer: Arc<Syncer>,
    pub sender: Arc<Sender>,
    pub place_id: i64,
}

pub fn lost(takes_effect: bool) -> Plan {
    Plan {
        takes_effect,
        answer_arrives: false,
        answer_instead: None,
    }
}

fn problem(status: u16, code: &str) -> Plan {
    answers(status, json!({ "error": { "code": code } }))
}

impl Desk {
    async fn unlinked() -> Option<Self> {
        let setup = Setup::start().await?;
        let fake = FakeRepull::start().await;
        fake.world().first_place_id = unused_place_id();
        fake.world().first_reservation_id = unused_place_id();
        let place = NewPlace {
            nightly_cents: STAY_CENTS / 2,
            ..cabin()
        };
        let place_id = client_of(&fake).create_listing(&place).await.unwrap();
        let host = setup.host_id.to_string();
        let others = lookup("true", KEY, &host, &fake.url);
        let settings = move |name: &str| match name {
            "REPULL_WEBHOOK_SECRET" => super::events::SECRET.to_owned(),
            _ => others(name),
        };
        let link = Arc::new(Link::from_lookup(settings, &setup.pool).unwrap());
        let prices = Arc::new(PostgresPricingStore::new(setup.pool.clone()));
        let syncer = Arc::new(Syncer::new(link.clone(), prices));
        let sender = Sender::new(link.clone(), syncer.clone(), Arc::new(Contacts));
        fake.world().calls.clear();
        Some(Self {
            setup,
            fake,
            link,
            syncer,
            sender: Arc::new(sender),
            place_id,
        })
    }

    pub async fn open() -> Option<Self> {
        let desk = Self::unlinked().await?;
        desk.link_place().await;
        Some(desk)
    }

    async fn open_connected() -> Option<Self> {
        let desk = Self::unlinked().await?;
        desk.at_repull(|place| place.checks_dates = true);
        desk.link_place().await;
        Some(desk)
    }

    fn at_repull(&self, change: impl FnOnce(&mut FakePlace)) {
        let mut world = self.fake.world();
        change(world.places.get_mut(&self.place_id).unwrap());
    }

    async fn link_place(&self) {
        self.syncer
            .link_place(self.setup.host_id, self.setup.listing_id, self.place_id)
            .await
            .expect("link the place");
        self.fake.world().calls.clear();
    }

    fn bookings(&self) -> BookingService {
        self.setup
            .bookings()
            .with_booking_system(self.sender.clone())
    }

    fn cancellations(&self) -> CancellationService {
        self.setup
            .cancellations()
            .with_booking_system(self.sender.clone())
    }

    pub async fn approve(&self, booking_id: Uuid) -> Result<Detail, bookings::Error> {
        self.bookings()
            .approve(self.setup.host_id, booking_id)
            .await
    }

    async fn detail(&self, booking_id: Uuid) -> Detail {
        self.bookings()
            .get(self.setup.host_id, booking_id)
            .await
            .expect("read the booking")
    }

    pub async fn booked(&self, days_ahead: u64) -> Uuid {
        let booking_id = self.setup.request(days_ahead).await;
        self.approve(booking_id).await.expect("approve");
        booking_id
    }

    pub fn calls(&self, part: &str) -> usize {
        let world = self.fake.world();
        world
            .calls
            .iter()
            .filter(|(call, _)| call.contains(part))
            .count()
    }

    fn every_call(&self) -> Vec<String> {
        let world = self.fake.world();
        world.calls.iter().map(|(call, _)| call.clone()).collect()
    }

    fn asks(&self) -> usize {
        let world = self.fake.world();
        world.calls.iter().filter(|(call, _)| call == ASK).count()
    }

    fn live(&self) -> usize {
        self.live_and_ended().0
    }

    fn live_and_ended(&self) -> (usize, usize) {
        let world = self.fake.world();
        let ours = || {
            world
                .reservations
                .values()
                .filter(|reservation| reservation.source == "direct")
        };
        let live = ours()
            .filter(|reservation| reservation.status == "confirmed")
            .count();
        (live, ours().count() - live)
    }

    async fn open_there(&self, days_ahead: u64) -> Vec<bool> {
        client_of(&self.fake)
            .availability(self.place_id, day(days_ahead), day(days_ahead + 1))
            .await
            .unwrap()
            .iter()
            .map(|night| night.available)
            .collect()
    }

    pub async fn closed_here(&self, days_ahead: u64) -> bool {
        sqlx::query_scalar(
            "SELECT EXISTS (
                 SELECT 1 FROM app.listing_calendar_blocks
                 WHERE listing_id = $1 AND starts_on < $3 AND ends_on > $2
             )",
        )
        .bind(self.setup.listing_id)
        .bind(day(days_ahead))
        .bind(day(days_ahead + 2))
        .fetch_one(&self.setup.admin)
        .await
        .unwrap()
    }

    pub fn taken_elsewhere(&self, days_ahead: u64) {
        let stay =
            FakeReservation::from_airbnb(self.place_id, day(days_ahead), day(days_ahead + 2));
        self.fake
            .world()
            .reservations
            .insert(unused_place_id(), stay);
    }

    fn plan(&self, call: &'static str, plan: Plan) {
        self.fake.world().plans_for.push((call, plan));
    }

    async fn send_row(&self, booking_id: Uuid) -> Value {
        sqlx::query_scalar("SELECT to_jsonb(s) FROM app.repull_sends s WHERE s.booking_id = $1")
            .bind(booking_id)
            .fetch_optional(&self.setup.admin)
            .await
            .unwrap()
            .unwrap_or(Value::Null)
    }

    async fn state(&self, booking_id: Uuid) -> String {
        let row = self.send_row(booking_id).await;
        row["state"].as_str().unwrap_or("never saved").to_owned()
    }

    async fn until_state(&self, booking_id: Uuid, wanted: &str) {
        self.until(booking_id, "state", &json!(wanted)).await;
    }

    async fn until(&self, booking_id: Uuid, field: &str, wanted: &Value) {
        for _ in 0..200 {
            let row = self.send_row(booking_id).await;
            if row[field] == *wanted && row["lease"].is_null() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!(
            "wanted {field} {wanted}, but the send is {}",
            self.send_row(booking_id).await
        );
    }

    async fn until_open_here(&self, days_ahead: u64) {
        for _ in 0..200 {
            let checked_after_the_cancel: bool = sqlx::query_scalar(
                "SELECT EXISTS (
                     SELECT 1 FROM app.repull_places p
                     WHERE p.listing_id = $1 AND p.lease IS NULL AND p.sync_asked_at IS NULL
                       AND p.synced_at > (SELECT max(s.cancelled_at) FROM app.repull_sends s WHERE s.place_id = p.place_id)
                 )",
            )
            .bind(self.setup.listing_id)
            .fetch_one(&self.setup.admin)
            .await
            .unwrap();
            if checked_after_the_cancel && !self.closed_here(days_ahead).await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("the nights did not open again here");
    }

    async fn run_the_job(&self) {
        sqlx::query(
            "UPDATE app.repull_sends s SET retry_at = CASE
                 WHEN b.listing_id = $1 THEN now()
                 ELSE now() + interval '1 day'
             END
             FROM app.bookings b WHERE b.id = s.booking_id",
        )
        .bind(self.setup.listing_id)
        .execute(&self.setup.admin)
        .await
        .unwrap();
        let (one, two) = tokio::join!(self.sender.sweep(), self.sender.sweep());
        one.unwrap();
        two.unwrap();
    }

    async fn make_older(&self, booking_id: Uuid, statement: &'static str) {
        self.setup.run(statement, booking_id).await;
    }

    async fn host_cancellations_the_team_sees(&self) -> i64 {
        let team_member = self.setup.make_team_member().await;
        let store = PostgresCancellationStore::new(self.setup.pool.clone());
        cancellations::Store::admin_listings(
            &store,
            team_member,
            Utc::now() - HOST_CANCELLATION_PERIOD,
            i64::from(i32::MAX),
        )
        .await
        .unwrap()
        .iter()
        .find(|listing| listing.listing_id == self.setup.listing_id)
        .expect("the team sees the listing")
        .host_cancellations
    }

    fn set_nights_at_repull(&self, days_ahead: u64, open: bool) {
        self.at_repull(|place| {
            for night in [day(days_ahead), day(days_ahead + 1)] {
                place.nights.get_mut(&night).unwrap().open = open;
            }
        });
    }

    async fn notices(&self, booking_id: Uuid) -> Vec<(Uuid, String)> {
        let store = Arc::new(PostgresNotificationStore::new(self.setup.pool.clone()));
        let _ = JourneyService::new(store, Arc::new(Quiet)).sweep().await;
        sqlx::query_as(
            "SELECT account_id, body FROM app.notifications
             WHERE booking_id = $1 AND kind = 'booking_cancelled' ORDER BY body",
        )
        .bind(booking_id)
        .fetch_all(&self.setup.admin)
        .await
        .unwrap()
    }

    async fn assert_ended_without_a_charge(&self, booking_id: Uuid) {
        let setup = &self.setup;
        setup.until(booking_id, ("cancelled", "released")).await;
        assert_eq!(setup.world().charges, 0);
        assert_eq!(setup.world().intent_status(booking_id), "canceled");
        assert_eq!(
            setup.row(booking_id).await["cancelled_by"],
            json!("dates_taken")
        );
        assert_eq!(self.host_cancellations_the_team_sees().await, 0);
        assert_eq!(self.live_and_ended(), (0, 0), "none of ours at Repull");
        assert_eq!(self.state(booking_id).await, "refused");
        for account_id in [setup.guest_id, setup.host_id] {
            assert!(
                setup
                    .outside
                    .told(account_id)
                    .contains(&"cancelled".to_owned())
            );
        }
        let notices = self.notices(booking_id).await;
        let told = |account_id: Uuid, words: &str| {
            notices
                .iter()
                .any(|(to, body)| *to == account_id && body.contains(words))
        };
        assert_eq!(notices.len(), 2, "{notices:?}");
        assert!(told(setup.guest_id, "You were not charged"));
        assert!(told(setup.host_id, "does not count as a cancellation"));
    }
}

#[tokio::test]
async fn story_b_an_approved_stay_is_booked_at_repull_once_and_charged_once() {
    let Some(desk) = Desk::open().await else {
        return;
    };
    let booking_id = desk.setup.request(20).await;
    assert!(desk.every_call().is_empty(), "nothing before the approval");
    assert_eq!(desk.state(booking_id).await, "never saved");
    desk.approve(booking_id).await.expect("approve");

    assert_eq!(
        desk.every_call(),
        [
            format!("GET /v1/availability/{}", desk.place_id),
            ASK.to_owned()
        ],
        "one last look, then one booking"
    );
    assert_eq!(
        desk.fake.world().calls[1].1,
        json!({
            "listingId": desk.place_id,
            "checkIn": day(20),
            "checkOut": day(22),
            "guest": {
                "firstName": "Maria",
                "lastName": "Stone",
                "email": format!("{}@example.com", desk.setup.guest_id)
            },
            "status": "confirmed",
            "platform": "direct"
        })
    );
    assert_eq!(desk.live_and_ended(), (1, 0));
    assert_eq!(desk.open_there(20).await, [false, false]);
    assert_eq!(desk.setup.statuses(booking_id).await, ("confirmed", "paid"));
    assert_eq!(desk.setup.world().charges, 1);
    let there = *desk.fake.world().reservations.keys().next().unwrap();
    let row = desk.send_row(booking_id).await;
    assert_eq!(
        (&row["state"], &row["reservation_id"]),
        (&json!("sent"), &json!(there))
    );

    let calls = desk.every_call().len();
    let again = desk.approve(booking_id).await;
    assert!(
        matches!(again, Err(bookings::Error::NotAwaitingApproval)),
        "{again:?}"
    );
    desk.run_the_job().await;
    assert_eq!(desk.every_call().len(), calls);
    assert_eq!(desk.send_row(booking_id).await["state"], json!("sent"));
    assert_eq!(desk.setup.world().charges, 1);
}

#[tokio::test]
async fn story_c_a_cancelled_stay_is_cancelled_at_repull_and_the_nights_open_again() {
    let Some(desk) = Desk::open().await else {
        return;
    };
    let setup = &desk.setup;
    for (days_ahead, actor_id) in [(20, setup.guest_id), (30, setup.host_id)] {
        let booking_id = desk.booked(days_ahead).await;
        assert_eq!(desk.open_there(days_ahead).await, [false, false]);
        desk.fake.world().calls.clear();
        desk.cancellations()
            .cancel(actor_id, booking_id)
            .await
            .expect("cancel");
        desk.until_state(booking_id, "cancelled").await;
        assert_eq!(desk.live(), 0);
        desk.until_open_here(days_ahead).await;
        assert_eq!(desk.open_there(days_ahead).await, [true, true]);
        desk.run_the_job().await;
        assert_eq!(desk.calls(CANCEL), 1, "cancelled once");
    }
    assert_eq!(desk.live_and_ended(), (0, 2));
    assert_eq!(
        desk.host_cancellations_the_team_sees().await,
        1,
        "the host's own cancel counts, the guest's does not"
    );
    desk.booked(20).await;
    let after_the_host_cancelled = desk
        .bookings()
        .create_booking(setup.guest_id, setup.stay(30))
        .await;
    assert!(
        matches!(
            after_the_host_cancelled,
            Err(bookings::Error::BookingOverlaps)
        ),
        "our own rule keeps dates a host cancelled closed here: {after_the_host_cancelled:?}"
    );
}

#[tokio::test]
async fn story_d_nights_taken_just_before_approval_end_the_request_for_free() {
    let Some(desk) = Desk::open().await else {
        return;
    };
    let booking_id = desk.setup.request(20).await;
    desk.taken_elsewhere(21);
    let approved = desk.approve(booking_id).await;
    assert!(
        matches!(approved, Err(bookings::Error::DatesTaken)),
        "{approved:?}"
    );
    assert_eq!(desk.asks(), 0, "Repull would have said yes");
    desk.assert_ended_without_a_charge(booking_id).await;

    let calls = desk.asks();
    let again = desk.approve(booking_id).await;
    assert!(matches!(again, Err(bookings::Error::NotAwaitingApproval)));
    desk.run_the_job().await;
    assert_eq!(desk.asks(), calls);
}

#[tokio::test]
async fn a_night_missing_from_the_calendar_counts_as_taken() {
    let Some(desk) = Desk::open().await else {
        return;
    };
    let booking_id = desk.setup.request(20).await;
    desk.at_repull(|place| {
        place.nights.remove(&day(21));
    });
    let approved = desk.approve(booking_id).await;
    assert!(
        matches!(approved, Err(bookings::Error::DatesTaken)),
        "{approved:?}"
    );
    assert_eq!(desk.asks(), 0);
    desk.assert_ended_without_a_charge(booking_id).await;
}

#[tokio::test]
async fn a_connected_system_that_refuses_the_nights_ends_the_request_for_free() {
    let Some(desk) = Desk::open_connected().await else {
        return;
    };
    let booking_id = desk.setup.request(20).await;
    desk.plan(ASK, problem(409, "pms_unavailable"));
    let approved = desk.approve(booking_id).await;
    assert!(
        matches!(approved, Err(bookings::Error::DatesTaken)),
        "{approved:?}"
    );
    assert_eq!(desk.asks(), 1);
    desk.assert_ended_without_a_charge(booking_id).await;
}

#[tokio::test]
async fn a_connected_place_gets_a_note_and_no_email_from_repull() {
    let Some(desk) = Desk::open_connected().await else {
        return;
    };
    let booking_id = desk.booked(20).await;
    let seen = site_bookings::PostgresStore::new(desk.setup.pool.clone())
        .overview(desk.setup.host_id)
        .await
        .unwrap();
    let [listed] = seen.sent.as_slice() else {
        panic!("one sent booking: {seen:?}");
    };
    assert_eq!(listed.id, booking_id);
    let world = desk.fake.world();
    let (_, sent) = world.calls.iter().find(|(call, _)| call == ASK).unwrap();
    assert_eq!(sent["sendConfirmationEmail"], json!(false));
    let note = sent["notes"].as_str().unwrap();
    assert!(note.contains(&listed.code), "{note}");
    assert!(sent.get("totalPrice").is_none());
    let there = world.reservations.keys().next_back().unwrap();
    let numbers = (format!("DIR-{there}"), format!("PMS-{there}"));
    assert_eq!(listed.confirmation_code.as_ref(), Some(&numbers.0));
    assert_eq!(listed.pms_reservation_id.as_ref(), Some(&numbers.1));
}

#[tokio::test]
async fn story_g_two_approvals_at_once_make_one_booking_and_one_charge() {
    let Some(desk) = Desk::open().await else {
        return;
    };
    for days_ahead in [20, 30, 40] {
        let charges = desk.setup.world().charges;
        let live = desk.live();
        let booking_id = desk.setup.request(days_ahead).await;
        let (one, two) = tokio::join!(desk.approve(booking_id), desk.approve(booking_id));
        let worked = usize::from(one.is_ok()) + usize::from(two.is_ok());
        assert_eq!(worked, 1, "{one:?} {two:?}");
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(desk.live_and_ended(), (live + 1, 0));
        assert_eq!(desk.setup.world().charges, charges + 1);
        assert_eq!(desk.state(booking_id).await, "sent");
        assert_eq!(desk.setup.statuses(booking_id).await, ("confirmed", "paid"));
    }
    assert_eq!(desk.asks(), 3);
}

#[tokio::test]
async fn story_g_the_same_send_twice_makes_one_booking() {
    let Some(desk) = Desk::open().await else {
        return;
    };
    let booking_id = desk.setup.request(20).await;
    let detail = desk.detail(booking_id).await;
    let (one, two) = tokio::join!(desk.sender.reserve(&detail), desk.sender.reserve(&detail));
    assert_eq!(one.unwrap(), Reserved::Held);
    assert_eq!(two.unwrap(), Reserved::Held);
    assert_eq!(desk.sender.reserve(&detail).await.unwrap(), Reserved::Held);
    assert_eq!((desk.asks(), desk.live_and_ended()), (1, (1, 0)));
}

#[tokio::test]
async fn story_h_a_request_that_ends_before_approval_never_reaches_repull() {
    let Some(desk) = Desk::open().await else {
        return;
    };
    let setup = &desk.setup;
    let declined = setup.request(20).await;
    desk.bookings()
        .decline(setup.host_id, declined, "")
        .await
        .expect("decline");
    let withdrawn = setup.request(30).await;
    desk.bookings()
        .cancel(setup.guest_id, withdrawn)
        .await
        .expect("withdraw");
    let expired = setup.request(40).await;
    setup
        .run(
            "UPDATE app.bookings SET created_at = now() - interval '13 hours', requested_at = now() - interval '13 hours' WHERE id = $1",
            expired,
        )
        .await;
    desk.cancellations().expire_requests().await.unwrap();
    for (booking_id, status) in [
        (declined, "declined"),
        (withdrawn, "cancelled"),
        (expired, "cancelled"),
    ] {
        setup.until(booking_id, (status, "released")).await;
        assert_eq!(desk.state(booking_id).await, "never saved");
    }
    desk.run_the_job().await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(desk.every_call().is_empty(), "{:?}", desk.every_call());
    for days_ahead in [20, 30, 40] {
        assert_eq!(desk.open_there(days_ahead).await, [true, true]);
        assert!(!desk.closed_here(days_ahead).await);
    }
}

#[tokio::test]
async fn an_answer_lost_after_the_booking_was_made_is_found_and_not_made_again() {
    let Some(desk) = Desk::open().await else {
        return;
    };
    for (days_ahead, wait) in [
        (20, None),
        (
            30,
            Some(
                "UPDATE app.repull_sends SET key_made_at = now() - interval '25 hours', asked_at = now() - interval '25 hours' WHERE booking_id = $1",
            ),
        ),
    ] {
        let charges = desk.setup.world().charges;
        let asks = desk.asks();
        let booking_id = desk.setup.request(days_ahead).await;
        desk.plan(ASK, lost(true));
        let unsure = desk.approve(booking_id).await;
        assert!(
            matches!(unsure, Err(bookings::Error::BookingSystemUnavailable)),
            "{unsure:?}"
        );
        assert_eq!(
            desk.setup.statuses(booking_id).await,
            ("requested", "held"),
            "not guessed either way"
        );
        assert_eq!(desk.setup.world().charges, charges);
        if let Some(wait) = wait {
            desk.make_older(booking_id, wait).await;
        }
        desk.approve(booking_id).await.expect("approve again");
        assert_eq!(desk.asks(), asks + 1, "found, not asked for again");
        assert_eq!(desk.setup.world().charges, charges + 1);
        assert_eq!(desk.setup.statuses(booking_id).await, ("confirmed", "paid"));
    }
    assert_eq!(desk.live_and_ended(), (2, 0));
    assert_eq!(desk.calls(LOOK), 2);
}

#[tokio::test]
async fn an_ask_that_never_arrived_is_sent_again_with_the_same_key_after_a_look() {
    let Some(desk) = Desk::open().await else {
        return;
    };
    let booking_id = desk.setup.request(20).await;
    desk.plan(ASK, lost(false));
    let unsure = desk.approve(booking_id).await;
    assert!(matches!(
        unsure,
        Err(bookings::Error::BookingSystemUnavailable)
    ));
    let key = desk.send_row(booking_id).await["send_key"].clone();
    desk.approve(booking_id).await.expect("approve again");
    assert_eq!(desk.send_row(booking_id).await["send_key"], key);
    assert_eq!(
        desk.every_call(),
        [
            format!("GET /v1/availability/{}", desk.place_id),
            ASK.to_owned(),
            LOOK.to_owned(),
            format!("GET /v1/availability/{}", desk.place_id),
            ASK.to_owned(),
        ]
    );
    assert_eq!(desk.live_and_ended(), (1, 0));
}

#[tokio::test]
async fn closed_nights_soon_after_a_lost_answer_are_not_called_taken() {
    let Some(desk) = Desk::open().await else {
        return;
    };
    let booking_id = desk.setup.request(20).await;
    desk.plan(ASK, lost(false));
    desk.approve(booking_id).await.unwrap_err();
    desk.taken_elsewhere(20);
    let unsure = desk.approve(booking_id).await;
    assert!(
        matches!(unsure, Err(bookings::Error::BookingSystemUnavailable)),
        "{unsure:?}"
    );
    assert_eq!(desk.setup.statuses(booking_id).await, ("requested", "held"));
    desk.make_older(
        booking_id,
        "UPDATE app.repull_sends SET asked_at = now() - interval '6 minutes' WHERE booking_id = $1",
    )
    .await;
    let taken = desk.approve(booking_id).await;
    assert!(
        matches!(taken, Err(bookings::Error::DatesTaken)),
        "{taken:?}"
    );
    desk.assert_ended_without_a_charge(booking_id).await;
}

#[tokio::test]
async fn a_booking_repull_says_it_made_but_does_not_show_is_never_asked_for_again() {
    let Some(desk) = Desk::open_connected().await else {
        return;
    };
    let booking_id = desk.setup.request(20).await;
    desk.plan(ASK, problem(502, "reservation_created_in_pms_only"));
    for _ in 0..2 {
        let unsure = desk.approve(booking_id).await;
        assert!(
            matches!(unsure, Err(bookings::Error::BookingSystemUnavailable)),
            "{unsure:?}"
        );
    }
    assert_eq!(desk.asks(), 1);
    let guest = json!({ "firstName": "Maria", "lastName": "Stone" });
    let shown = FakeReservation {
        source: "direct",
        guest,
        ..FakeReservation::from_airbnb(desk.place_id, day(20), day(22))
    };
    desk.fake
        .world()
        .reservations
        .insert(unused_place_id(), shown);
    desk.approve(booking_id).await.expect("shown at last");
    assert_eq!((desk.asks(), desk.live()), (1, 1));
    assert_eq!(desk.setup.statuses(booking_id).await, ("confirmed", "paid"));
}

#[tokio::test]
async fn somebody_elses_direct_booking_is_never_taken_for_ours() {
    let Some(desk) = Desk::open().await else {
        return;
    };
    let booking_id = desk.setup.request(20).await;
    desk.plan(ASK, lost(false));
    desk.approve(booking_id).await.unwrap_err();
    let walk_in = FakeReservation {
        source: "direct",
        ..FakeReservation::from_airbnb(desk.place_id, day(20), day(22))
    };
    let walk_in_id = unused_place_id();
    desk.fake.world().reservations.insert(walk_in_id, walk_in);
    let unsure = desk.approve(booking_id).await;
    assert!(
        matches!(unsure, Err(bookings::Error::BookingSystemUnavailable)),
        "{unsure:?}"
    );
    let setup = &desk.setup;
    desk.bookings()
        .decline(setup.host_id, booking_id, "")
        .await
        .unwrap();
    desk.until(booking_id, "failures", &json!(1)).await;
    let theirs = desk.fake.world().reservations[&walk_in_id].status;
    assert_eq!(theirs, "confirmed", "not ours to cancel");
    assert_eq!(desk.calls(CANCEL), 0);
}

#[tokio::test]
async fn a_namesake_booked_through_a_channel_is_never_taken_for_ours() {
    let Some(desk) = Desk::open().await else {
        return;
    };
    let booking_id = desk.setup.request(20).await;
    desk.plan(ASK, lost(false));
    desk.approve(booking_id).await.unwrap_err();
    let namesake = FakeReservation {
        guest: json!({ "firstName": "Maria", "lastName": "Stone" }),
        ..FakeReservation::from_airbnb(desk.place_id, day(20), day(22))
    };
    let namesake_id = unused_place_id();
    desk.fake.world().reservations.insert(namesake_id, namesake);
    let unsure = desk.approve(booking_id).await;
    assert!(
        matches!(unsure, Err(bookings::Error::BookingSystemUnavailable)),
        "{unsure:?}"
    );
    assert_eq!(desk.state(booking_id).await, "sending");
    assert_eq!(desk.setup.statuses(booking_id).await, ("requested", "held"));
    assert_eq!(desk.setup.world().charges, 0);
    desk.bookings()
        .decline(desk.setup.host_id, booking_id, "")
        .await
        .unwrap();
    desk.until(booking_id, "failures", &json!(1)).await;
    let theirs = desk.fake.world().reservations[&namesake_id].status;
    assert_eq!(theirs, "confirmed", "not ours to cancel");
    assert_eq!(desk.calls(CANCEL), 0);
}

#[tokio::test]
async fn only_a_booking_repull_still_holds_can_be_confirmed() {
    let Some(desk) = Desk::open().await else {
        return;
    };
    for (days_ahead, status) in [(20, "no_show"), (30, "completed"), (40, "canceled")] {
        let booking_id = desk.setup.request(days_ahead).await;
        let detail = desk.detail(booking_id).await;
        assert_eq!(desk.sender.reserve(&detail).await.unwrap(), Reserved::Held);
        desk.fake
            .world()
            .reservations
            .values_mut()
            .last()
            .unwrap()
            .status = status;
        let approved = desk.approve(booking_id).await;
        if status == "canceled" {
            approved.expect("booked again, because the first one is over");
            assert_eq!(desk.setup.statuses(booking_id).await, ("confirmed", "paid"));
            continue;
        }
        assert!(
            matches!(approved, Err(bookings::Error::BookingSystemUnavailable)),
            "{status}: {approved:?}"
        );
        assert_eq!(desk.setup.statuses(booking_id).await, ("requested", "held"));
        assert_eq!(desk.setup.world().charges, 0, "{status}");
    }
    assert_eq!((desk.asks(), desk.live()), (4, 1));
}

#[tokio::test]
async fn a_calendar_that_could_not_be_refreshed_stops_before_repull_is_asked() {
    let Some(desk) = Desk::open().await else {
        return;
    };
    let booking_id = desk.setup.request(20).await;
    desk.taken_elsewhere(20);
    let listing_id = desk.setup.listing_id;
    let synced = desk.syncer.sync_listing(listing_id).await.unwrap();
    assert_eq!(synced, Synced::UpToDate);
    assert!(desk.closed_here(20).await);
    desk.fake.world().reservations.clear();
    let held = desk.link.store.claim_place(listing_id).await.unwrap();
    let another_check = held.expect("another check is running");

    let unsure = desk.approve(booking_id).await;
    assert!(
        matches!(unsure, Err(bookings::Error::BookingSystemUnavailable)),
        "{unsure:?}"
    );
    assert_eq!(desk.asks(), 0);
    assert_eq!(desk.setup.statuses(booking_id).await, ("requested", "held"));

    let store = &desk.link.store;
    store
        .record_sync_failure(&another_check, "it stopped")
        .await
        .unwrap();
    desk.approve(booking_id).await.expect("approve again");
    assert_eq!((desk.asks(), desk.live()), (1, 1));
}

#[tokio::test]
async fn nights_still_closed_by_our_own_cancelled_booking_are_not_called_taken() {
    let Some(desk) = Desk::open().await else {
        return;
    };
    let first = desk.booked(20).await;
    desk.plan(ASK, problem(503, "down"));
    desk.cancellations()
        .cancel(desk.setup.guest_id, first)
        .await
        .unwrap();
    desk.until(first, "failures", &json!(1)).await;
    let after_a_leftover = desk.setup.request(20).await;

    let sent_before = desk.setup.request(30).await;
    let detail = desk.detail(sent_before).await;
    desk.sender.reserve(&detail).await.unwrap();
    desk.make_older(
        sent_before,
        "UPDATE app.repull_sends SET wanted_at = now() - interval '6 minutes' WHERE booking_id = $1",
    )
    .await;
    desk.sender.sweep().await.unwrap();
    assert_eq!(desk.state(sent_before).await, "cancelled");

    for (days_ahead, booking_id) in [(20, after_a_leftover), (30, sent_before)] {
        desk.set_nights_at_repull(days_ahead, false);
        let unsure = desk.approve(booking_id).await;
        assert!(
            matches!(unsure, Err(bookings::Error::BookingSystemUnavailable)),
            "{days_ahead}: {unsure:?}"
        );
        assert_eq!(desk.setup.statuses(booking_id).await, ("requested", "held"));
        desk.set_nights_at_repull(days_ahead, true);
        desk.approve(booking_id).await.expect("open again");
    }
    assert_eq!(desk.state(first).await, "cancelled");
}

#[tokio::test]
async fn a_booking_number_that_could_not_be_saved_is_logged() {
    let Some(desk) = Desk::open().await else {
        return;
    };
    let booking_id = desk.setup.request(20).await;
    let (before_the_look, before_the_ask) = (Arc::new(Barrier::new(2)), Arc::new(Barrier::new(2)));
    desk.fake.world().held_at = Some(before_the_look.clone());
    let captured = Captured::default();
    let guard = captured.install();
    let (approved, ()) = tokio::join!(desk.approve(booking_id), async {
        before_the_look.wait().await;
        desk.fake.world().held_at = Some(before_the_ask.clone());
        before_the_look.wait().await;
        before_the_ask.wait().await;
        desk.make_older(
            booking_id,
            "UPDATE app.repull_sends SET lease = gen_random_uuid(), leased_until = now() - interval '1 second' WHERE booking_id = $1",
        )
        .await;
        before_the_ask.wait().await;
    });
    drop(guard);
    approved.expect("found again and confirmed");
    assert_eq!((desk.asks(), desk.live()), (1, 1));
    let made = *desk.fake.world().reservations.keys().next().unwrap();
    let lines = captured.lines("Save the number of a booking Repull made");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["level"], "error");
    assert_eq!(lines[0]["reservation_id"], json!(made));
    assert_eq!(lines[0]["booking_id"], json!(booking_id));
    assert!(!lines[0].to_string().contains("example.com"));
    assert!(!lines[0].to_string().contains(KEY));
}

#[tokio::test]
async fn a_charge_that_fails_for_good_takes_the_booking_back_from_repull() {
    let Some(desk) = Desk::open().await else {
        return;
    };
    let booking_id = desk.setup.request(20).await;
    desk.setup
        .world()
        .captures
        .push_back(CaptureAnswer::Refused);
    let approved = desk.approve(booking_id).await;
    assert!(
        matches!(approved, Err(bookings::Error::PaymentFailed)),
        "{approved:?}"
    );
    desk.until_state(booking_id, "cancelled").await;
    assert_eq!(desk.live_and_ended(), (0, 1));
    desk.until_open_here(20).await;
    assert_eq!(desk.setup.world().charges, 0);
    assert_eq!(
        desk.setup.row(booking_id).await["cancelled_by"],
        json!("payment_failed")
    );
}

#[tokio::test]
async fn a_charge_that_fails_later_in_the_payment_job_is_taken_back_by_the_repull_job() {
    let Some(desk) = Desk::open().await else {
        return;
    };
    let booking_id = desk.setup.request(20).await;
    desk.setup.world().captures.extend([
        CaptureAnswer::TryAgainLater,
        CaptureAnswer::TryAgainLater,
        CaptureAnswer::Refused,
    ]);
    desk.approve(booking_id).await.expect("confirmed, charging");
    desk.setup.service().check_open_payments().await.unwrap();
    assert_eq!(desk.setup.statuses(booking_id).await.0, "cancelled");
    assert_eq!(desk.live(), 1, "nobody told Repull yet");
    desk.run_the_job().await;
    assert_eq!(desk.live_and_ended(), (0, 1));
    assert_eq!(desk.calls(CANCEL), 1, "two jobs at once, one cancel");
}

#[tokio::test]
async fn a_guest_can_cancel_while_repull_is_down_and_the_job_cancels_there_later() {
    let Some(desk) = Desk::open().await else {
        return;
    };
    let booking_id = desk.booked(20).await;
    let there = *desk.fake.world().reservations.keys().next().unwrap();
    desk.fake
        .world()
        .plans_for
        .extend([(ASK, problem(503, "down")), (ASK, lost(true))]);
    let options = desk
        .cancellations()
        .cancel(desk.setup.guest_id, booking_id)
        .await
        .expect("the guest is never held up");
    assert!(options.cancellation.is_some());
    desk.until(booking_id, "failures", &json!(1)).await;
    assert_eq!(desk.live(), 1);
    assert_eq!(desk.state(booking_id).await, "sent");

    desk.run_the_job().await;
    desk.until(booking_id, "failures", &json!(2)).await;
    assert_eq!(desk.live(), 0, "it worked, but the answer was lost");
    assert_eq!(desk.state(booking_id).await, "sent");
    desk.run_the_job().await;
    assert_eq!(desk.state(booking_id).await, "cancelled");
    desk.until_open_here(20).await;
    let calls = desk.every_call();
    desk.run_the_job().await;
    assert_eq!(desk.every_call(), calls, "nothing left to do");
    let cancel = format!("{ASK}/{there}{CANCEL}");
    assert_eq!(calls.iter().filter(|call| **call == cancel).count(), 3);
}

#[tokio::test]
async fn an_approval_that_was_abandoned_leaves_no_booking_at_repull() {
    let Some(desk) = Desk::open().await else {
        return;
    };
    const ABANDONED: &str = "UPDATE app.repull_sends SET wanted_at = now() - interval '6 minutes' WHERE booking_id = $1";
    let booking_id = desk.setup.request(20).await;
    let detail = desk.detail(booking_id).await;
    desk.sender.reserve(&detail).await.unwrap();
    desk.run_the_job().await;
    assert_eq!(desk.live(), 1, "the approval may still be running");
    desk.make_older(booking_id, ABANDONED).await;
    desk.run_the_job().await;
    assert_eq!(desk.live_and_ended(), (0, 1));
    assert_eq!(desk.setup.statuses(booking_id).await, ("requested", "held"));

    desk.approve(booking_id).await.expect("approve after all");
    assert_eq!(desk.live_and_ended(), (1, 1));
    let row = desk.send_row(booking_id).await;
    assert_eq!(
        row["send_key"],
        json!(format!("repull-booking-{booking_id}-2"))
    );
    assert_eq!(row["past_reservations"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn a_lost_answer_nobody_comes_back_for_is_looked_up_and_cancelled() {
    let Some(desk) = Desk::open().await else {
        return;
    };
    let made = desk.setup.request(20).await;
    desk.plan(ASK, lost(true));
    desk.approve(made).await.unwrap_err();
    let never_made = desk.setup.request(30).await;
    desk.plan(ASK, lost(false));
    desk.approve(never_made).await.unwrap_err();
    assert_eq!(desk.live(), 1);
    for booking_id in [made, never_made] {
        desk.bookings()
            .decline(desk.setup.host_id, booking_id, "")
            .await
            .unwrap();
    }
    desk.until_state(made, "cancelled").await;
    assert_eq!(desk.live_and_ended(), (0, 1));
    desk.until(never_made, "failures", &json!(1)).await;
    assert_eq!(
        desk.state(never_made).await,
        "sending",
        "too soon to be sure"
    );
    desk.make_older(
        never_made,
        "UPDATE app.repull_sends SET asked_at = now() - interval '6 minutes' WHERE booking_id = $1",
    )
    .await;
    desk.run_the_job().await;
    assert_eq!(desk.state(never_made).await, "dropped");
    assert_eq!(desk.asks(), 2);
}

#[tokio::test]
async fn a_guest_who_withdraws_while_the_booking_is_being_sent_leaves_nothing_behind() {
    let Some(desk) = Desk::open().await else {
        return;
    };
    let booking_id = desk.setup.request(20).await;
    let (before_the_look, before_the_ask) = (Arc::new(Barrier::new(2)), Arc::new(Barrier::new(2)));
    desk.fake.world().held_at = Some(before_the_look.clone());
    let (approved, ()) = tokio::join!(desk.approve(booking_id), async {
        before_the_look.wait().await;
        desk.fake.world().held_at = Some(before_the_ask.clone());
        before_the_look.wait().await;
        before_the_ask.wait().await;
        desk.bookings()
            .cancel(desk.setup.guest_id, booking_id)
            .await
            .expect("withdraw");
        before_the_ask.wait().await;
    });
    assert!(
        matches!(approved, Err(bookings::Error::NotAwaitingApproval)),
        "{approved:?}"
    );
    assert_eq!(desk.asks(), 1);
    desk.until_state(booking_id, "cancelled").await;
    assert_eq!(desk.live_and_ended(), (0, 1));
    desk.setup
        .until(booking_id, ("cancelled", "released"))
        .await;
    assert_eq!(desk.setup.world().charges, 0);
}

#[tokio::test]
async fn an_old_booking_of_ours_is_cleared_before_the_same_nights_are_sent_again() {
    let Some(desk) = Desk::open().await else {
        return;
    };
    let first = desk.booked(20).await;
    desk.fake
        .world()
        .plans_for
        .extend([(ASK, problem(503, "down")), (ASK, problem(503, "down"))]);
    desk.cancellations()
        .cancel(desk.setup.guest_id, first)
        .await
        .unwrap();
    desk.until(first, "failures", &json!(1)).await;
    let second = desk.setup.request(20).await;
    let stuck = desk.approve(second).await;
    assert!(
        matches!(stuck, Err(bookings::Error::BookingSystemUnavailable)),
        "{stuck:?}"
    );
    assert_eq!(
        desk.setup.statuses(second).await,
        ("requested", "held"),
        "our own old booking is not somebody else's"
    );
    desk.approve(second).await.expect("cleared, then booked");
    assert_eq!(desk.state(first).await, "cancelled");
    assert_eq!(desk.live_and_ended(), (1, 1));
}

#[tokio::test]
async fn dates_another_calendar_holds_here_are_never_sent() {
    let Some(desk) = Desk::open().await else {
        return;
    };
    let booking_id = desk.setup.request(20).await;
    let feed = Feed {
        id: Uuid::new_v4(),
        name: "Other site".to_owned(),
        url: format!("https://other.test/{}.ics", Uuid::new_v4()),
        ..Feed::default()
    };
    let dates = [Range {
        starts_on: day(21),
        ends_on: day(23),
    }];
    calendars::Store::add_feed(
        &PostgresCalendarStore::new(desk.setup.pool.clone()),
        desk.setup.host_id,
        desk.setup.listing_id,
        &feed,
        &dates,
        Utc::now(),
    )
    .await
    .unwrap();
    let with_repull = desk.approve(booking_id).await;
    let without = desk
        .setup
        .bookings()
        .approve(desk.setup.host_id, booking_id)
        .await;
    assert!(
        matches!(with_repull, Err(bookings::Error::BookingOverlaps)),
        "{with_repull:?}"
    );
    assert!(without.is_err());
    assert!(desk.every_call().is_empty());
    assert_eq!(desk.state(booking_id).await, "dropped");
    assert_eq!(desk.setup.statuses(booking_id).await, ("requested", "held"));
}

#[tokio::test]
async fn a_refusal_that_made_nothing_can_be_tried_again_at_once() {
    let Some(desk) = Desk::open().await else {
        return;
    };
    for (days_ahead, status, code) in [
        (20, 429, "rate_limit_exceeded"),
        (30, 422, "invalid_params"),
        (40, 403, "listing_inactive"),
    ] {
        let booking_id = desk.setup.request(days_ahead).await;
        desk.plan(ASK, problem(status, code));
        let refused = desk.approve(booking_id).await;
        assert!(
            matches!(refused, Err(bookings::Error::BookingSystemUnavailable)),
            "{code}: {refused:?}"
        );
        assert_eq!(
            desk.send_row(booking_id).await["asked_at"],
            Value::Null,
            "{code}"
        );
        let looks = desk.calls(LOOK);
        desk.approve(booking_id).await.expect(code);
        assert_eq!(desk.calls(LOOK), looks, "{code}: nothing to look for");
    }
    assert_eq!(desk.live_and_ended(), (3, 0));
}

#[tokio::test]
async fn the_database_refuses_to_confirm_a_stay_repull_does_not_hold() {
    let Some(desk) = Desk::open().await else {
        return;
    };
    let booking_id = desk.setup.request(20).await;
    desk.plan(ASK, lost(false));
    desk.approve(booking_id).await.unwrap_err();
    let around = desk
        .setup
        .bookings()
        .approve(desk.setup.host_id, booking_id)
        .await;
    assert!(
        matches!(around, Err(bookings::Error::BookingSystemUnavailable)),
        "{around:?}"
    );
    assert_eq!(desk.setup.statuses(booking_id).await, ("requested", "held"));
    assert_eq!(desk.setup.world().charges, 0);
}

#[tokio::test]
async fn a_place_that_is_not_linked_or_a_host_that_is_off_never_touches_repull() {
    let Some(desk) = Desk::unlinked().await else {
        return;
    };
    let setup = &desk.setup;
    let unlinked = desk.booked(20).await;
    desk.cancellations()
        .cancel(setup.guest_id, unlinked)
        .await
        .unwrap();
    desk.link_place().await;
    let nobody = lookup("true", KEY, "", &desk.fake.url);
    let link = Arc::new(Link::from_lookup(nobody, &setup.pool).unwrap());
    let prices = Arc::new(PostgresPricingStore::new(setup.pool.clone()));
    let syncer = Arc::new(Syncer::new(link.clone(), prices));
    let off = Arc::new(Sender::new(link, syncer, Arc::new(Contacts)));
    let host_off = setup.request(30).await;
    setup
        .bookings()
        .with_booking_system(off.clone())
        .approve(setup.host_id, host_off)
        .await
        .expect("approve as before");
    let switched_off = setup.paid(40).await;
    setup
        .cancellations()
        .with_booking_system(off)
        .cancel(setup.guest_id, host_off)
        .await
        .unwrap();
    desk.run_the_job().await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    for booking_id in [unlinked, host_off, switched_off] {
        assert_eq!(desk.state(booking_id).await, "never saved");
    }
    assert_eq!(setup.world().charges, 3);
    assert!(desk.every_call().is_empty(), "{:?}", desk.every_call());
}
