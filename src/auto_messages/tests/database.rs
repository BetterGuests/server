use std::sync::Arc;

use sqlx::PgPool;
use tokio::sync::{Mutex, MutexGuard};
use uuid::Uuid;

use super::super::*;
use crate::listings::{
    Address, Amenity, CreateListingInput, ListingService, ListingType, PostgresListingStore,
    PropertyType,
};
use crate::messages::{self, Message, MessageService, OpenTarget, PostgresMessageStore};
use crate::notifications::{self, JourneyService};
use crate::stays::{
    ArrivalDetails, DEFAULT_CHECK_IN_TIME, DEFAULT_CHECK_OUT_TIME, DEFAULT_TIME_ZONE, GuideInput,
    PostgresStayStore, Schedule, StayService,
};
use crate::{db, testing};

static OUTBOX: Mutex<()> = Mutex::const_new(());

struct Silent;

impl notifications::Publisher for Silent {
    fn publish(&self, _: Uuid, _: &str, _: &notifications::Event) {}
}

struct World {
    _exclusive: MutexGuard<'static, ()>,
    pool: PgPool,
    superuser: PgPool,
    host: Uuid,
    other_host: Uuid,
    stranger: Uuid,
    listing: Uuid,
    automatic: Arc<AutoMessageService>,
    journey: JourneyService,
    messages: MessageService,
    stays: StayService,
}

impl World {
    async fn new() -> Option<Self> {
        let pool = testing::pool().await?;
        let superuser = testing::superuser_pool().await?;
        let exclusive = OUTBOX.lock().await;
        let store = Arc::new(PostgresAutoMessageStore::new(pool.clone()));
        let automatic = Arc::new(AutoMessageService::new(store.clone(), store.clone(), store));
        let stay_store = Arc::new(PostgresStayStore::new(pool.clone()));
        let host = testing::signed_up_account(&pool).await;
        let journey = JourneyService::new(
            Arc::new(testing::OwnJourneys::new(pool.clone(), host)),
            Arc::new(Silent),
        );
        journey.with_automatic_messages(automatic.clone());
        let mut world = Self {
            _exclusive: exclusive,
            host,
            journey,
            other_host: testing::signed_up_account(&pool).await,
            stranger: testing::signed_up_account(&pool).await,
            listing: Uuid::nil(),
            messages: MessageService::new(Arc::new(PostgresMessageStore::new(pool.clone())))
                .with_private_bodies(automatic.clone()),
            automatic,
            stays: StayService::new(stay_store.clone(), stay_store),
            pool,
            superuser,
        };
        world.listing = world.new_listing("Message House", "1", 32.2, -110.9).await;
        Some(world)
    }

    async fn new_listing(&self, title: &str, number: &str, latitude: f64, longitude: f64) -> Uuid {
        let input = CreateListingInput {
            title: title.to_owned(),
            description: "A complete listing used by the automatic message test.".to_owned(),
            address: Address {
                line1: format!("{number} Auto Way {}", testing::unique_street_code()),
                city: "Tucson".to_owned(),
                country_code: "US".to_owned(),
                latitude,
                longitude,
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
        };
        let listing = ListingService::new(Arc::new(PostgresListingStore::new(self.pool.clone())))
            .create_listing(self.host, input)
            .await
            .expect("create listing")
            .id;
        let mut tx = db::user_tx(&self.pool, self.host).await.expect("begin");
        sqlx::query("UPDATE app.listings SET status = 'published' WHERE id = $1")
            .bind(listing)
            .execute(&mut *tx)
            .await
            .expect("publish");
        tx.commit().await.expect("commit");
        listing
    }

    async fn second_listing(&self) -> Uuid {
        self.new_listing("Second Message House", "2", 32.3, -110.8)
            .await
    }

    async fn execute_as(
        &self,
        user: Uuid,
        statement: &'static str,
        ids: &[Uuid],
    ) -> Result<(), sqlx::Error> {
        let mut tx = db::user_tx(&self.pool, user).await?;
        let mut query = sqlx::query(statement);
        for id in ids {
            query = query.bind(*id);
        }
        query.execute(&mut *tx).await?;
        tx.commit().await
    }

    async fn count(&self, user: Uuid, statement: &'static str, ids: &[Uuid]) -> i64 {
        let mut tx = db::user_tx(&self.pool, user).await.expect("begin");
        let mut query = sqlx::query_scalar(statement);
        for id in ids {
            query = query.bind(*id);
        }
        query.fetch_one(&mut *tx).await.expect("count")
    }

    async fn administer(&self, statement: &'static str, id: Uuid) {
        sqlx::query(statement)
            .bind(id)
            .execute(&self.superuser)
            .await
            .expect("administer");
    }

    async fn request(&self, starts_in_days: i32) -> (Uuid, Uuid) {
        self.request_on(self.listing, starts_in_days).await
    }

    async fn request_on(&self, listing: Uuid, starts_in_days: i32) -> (Uuid, Uuid) {
        let guest = testing::signed_up_account(&self.pool).await;
        let booking = Uuid::new_v4();
        self.execute_as(
            guest,
            "INSERT INTO app.account_names (account_id, display_name) VALUES ($1, 'Maria S.')",
            &[guest],
        )
        .await
        .expect("name guest");
        let mut tx = db::user_tx(&self.pool, guest).await.expect("begin");
        sqlx::query(
            "INSERT INTO app.bookings (id, listing_id, guest_id, status, starts_on, ends_on)
			 VALUES ($1, $2, $3, 'requested', CURRENT_DATE + $4::int, CURRENT_DATE + $4::int + 2)",
        )
        .bind(booking)
        .bind(listing)
        .bind(guest)
        .bind(starts_in_days)
        .execute(&mut *tx)
        .await
        .expect("request stay");
        tx.commit().await.expect("commit");
        (guest, booking)
    }

    async fn confirm(&self, booking: Uuid) {
        self.administer(
            "UPDATE app.bookings SET status = 'confirmed' WHERE id = $1",
            booking,
        )
        .await;
    }

    async fn pay(&self, booking: Uuid, status: &str) {
        sqlx::query(
            "INSERT INTO app.payments (id, booking_id, guest_id, host_id, stripe_payment_intent_id, amount_cents, currency, status, last_event_at)
		 SELECT gen_random_uuid(), b.id, b.guest_id, l.host_id, 'pi_' || b.id, 10000, 'usd', $2, now()
		 FROM app.bookings b JOIN app.listings l ON l.id = b.listing_id WHERE b.id = $1",
        )
        .bind(booking)
        .bind(status)
        .execute(&self.superuser)
        .await
        .expect("pay");
    }

    async fn end_free_cancellation(&self, booking: Uuid) {
        self.administer(
            "UPDATE app.bookings SET decided_at = now() - interval '5 hours' WHERE id = $1",
            booking,
        )
        .await;
        self.administer(
            "UPDATE app.payments SET last_event_at = now() - interval '5 hours' WHERE booking_id = $1",
            booking,
        )
        .await;
        self.administer(
            "UPDATE app.listing_auto_messages SET active_since = now() - interval '1 day' WHERE host_id = $1",
            self.host,
        )
        .await;
    }

    async fn paid_stay(&self, listing: Uuid, starts_in_days: i32) -> (Uuid, Uuid) {
        let (guest, booking) = self.request_on(listing, starts_in_days).await;
        self.confirm(booking).await;
        self.pay(booking, "succeeded").await;
        self.end_free_cancellation(booking).await;
        (guest, booking)
    }

    async fn create(&self, input: Input) -> AutoMessage {
        self.automatic
            .create(self.host, Some(self.listing), input)
            .await
            .expect("create message")
    }

    async fn create_for_host(&self, input: Input) -> AutoMessage {
        self.automatic
            .create(self.host, None, input)
            .await
            .expect("create host message")
    }

    async fn save_guide(&self, listing: Uuid, code: &str) {
        let input = GuideInput {
            schedule: Schedule {
                check_in_time: DEFAULT_CHECK_IN_TIME.to_owned(),
                check_out_time: DEFAULT_CHECK_OUT_TIME.to_owned(),
                time_zone: DEFAULT_TIME_ZONE.to_owned(),
            },
            details: ArrivalDetails {
                entry_instructions: "Keys are in the blue box".to_owned(),
                entry_code: code.to_owned(),
                ..ArrivalDetails::default()
            },
        };
        self.stays
            .save_guide(self.host, listing, input)
            .await
            .expect("save guide");
    }

    async fn send(&self) -> usize {
        self.automatic.send_due().await.expect("send due")
    }

    async fn sweep(&self) {
        self.journey.sweep().await.expect("sweep");
    }

    async fn thread(&self, viewer: Uuid) -> Vec<Message> {
        let threads = self.messages.list(viewer).await.expect("list threads");
        let Some(first) = threads.first() else {
            return Vec::new();
        };
        self.messages
            .messages(viewer, first.id, None, 50)
            .await
            .expect("list messages")
            .messages
    }

    async fn private(&self, viewer: Uuid) -> Message {
        self.thread(viewer)
            .await
            .into_iter()
            .find(|message| message.private)
            .expect("a private message in the thread")
    }

    async fn private_details(&self, viewer: Uuid) -> String {
        self.thread(viewer)
            .await
            .into_iter()
            .find(|message| message.private)
            .map(|message| message.details)
            .unwrap_or_default()
    }

    async fn automatic_messages(&self, viewer: Uuid) -> usize {
        self.thread(viewer)
            .await
            .iter()
            .filter(|message| message.automatic)
            .count()
    }

    async fn has_welcome(&self, viewer: Uuid, body: &str) -> bool {
        self.thread(viewer)
            .await
            .iter()
            .any(|message| message.automatic && message.body == body)
    }
}

fn welcome() -> Input {
    Input {
        name: "Welcome".to_owned(),
        trigger: Trigger::BOOKING_CONFIRMED,
        body: "Hi {guest_name}, welcome.".to_owned(),
        private: false,
        enabled: true,
    }
}

fn steps() -> Input {
    Input {
        name: "How to get in".to_owned(),
        trigger: Trigger::BEFORE_CHECK_IN,
        body: "{entry_instructions}\nCode: {entry_code}\nWi-Fi: {wifi_name}".to_owned(),
        private: false,
        enabled: true,
    }
}

fn door_code() -> Input {
    Input {
        name: "Door code".to_owned(),
        trigger: Trigger::BEFORE_CHECK_IN,
        body: "Hi {guest_name}, your entry code is {entry_code}.".to_owned(),
        private: false,
        enabled: true,
    }
}

const SEEN_ROWS: &str = "SELECT count(*) FROM app.listing_auto_messages WHERE id = $1";
const FORGED_ON_LISTING: &str = "INSERT INTO app.listing_auto_messages (id, listing_id, host_id, name, trigger, body, private, enabled, active_since, created_at, updated_at)
				 VALUES (gen_random_uuid(), $1, $2, 'x', 'check_in_day', 'x', false, true, now(), now(), now())";

#[tokio::test]
async fn only_the_listing_host_can_manage_its_messages() {
    let Some(w) = World::new().await else {
        return;
    };
    let listing = Some(w.listing);
    let mine = w.create(welcome()).await;
    for intruder in [w.other_host, w.stranger] {
        let read = w.automatic.overview(intruder, listing).await;
        assert!(matches!(read, Err(Error::ListingNotFound)), "{read:?}");
        let created = w.automatic.create(intruder, listing, welcome()).await;
        assert!(
            matches!(created, Err(Error::ListingNotFound)),
            "{created:?}"
        );
        let updated = w
            .automatic
            .update(intruder, listing, mine.id, steps())
            .await;
        assert!(
            matches!(updated, Err(Error::MessageNotFound)),
            "{updated:?}"
        );
        let deleted = w.automatic.delete(intruder, listing, mine.id).await;
        assert!(
            matches!(deleted, Err(Error::MessageNotFound)),
            "{deleted:?}"
        );
        assert_eq!(w.count(intruder, SEEN_ROWS, &[mine.id]).await, 0);
        let forged = w
            .execute_as(intruder, FORGED_ON_LISTING, &[w.listing, intruder])
            .await;
        assert!(forged.is_err(), "inserted on someone else's listing");
    }
    let overview = w
        .automatic
        .overview(w.host, listing)
        .await
        .expect("host overview");
    assert_eq!(overview.listing_title, "Message House");
    assert_eq!(overview.messages.len(), 1);
    assert_eq!(overview.messages[0].input.body, mine.input.body);
    w.automatic
        .delete(w.host, listing, mine.id)
        .await
        .expect("delete own");
}

#[tokio::test]
async fn a_listing_holds_at_most_ten_messages() {
    let Some(w) = World::new().await else {
        return;
    };
    for _ in 0..MAX_PER_LISTING {
        w.create(welcome()).await;
    }
    let eleventh = w.automatic.create(w.host, Some(w.listing), welcome()).await;
    assert!(matches!(eleventh, Err(Error::TooMany)), "{eleventh:?}");
}

#[tokio::test]
async fn unpaid_cancelled_and_requested_bookings_get_nothing() {
    let Some(w) = World::new().await else {
        return;
    };
    w.save_guide(w.listing, "4821").await;
    w.create(welcome()).await;
    w.create(steps()).await;

    w.request(1).await;
    let (_, unpaid) = w.request(4).await;
    w.confirm(unpaid).await;
    let (_, failed) = w.request(7).await;
    w.confirm(failed).await;
    w.pay(failed, "failed").await;
    let (cancelled_guest, cancelled) = w.request(10).await;
    w.confirm(cancelled).await;
    w.pay(cancelled, "succeeded").await;
    w.administer(
        "UPDATE app.bookings SET status = 'cancelled' WHERE id = $1",
        cancelled,
    )
    .await;

    assert_eq!(w.send().await, 0);
    assert!(w.thread(cancelled_guest).await.is_empty());
}

#[tokio::test]
async fn each_message_is_posted_once_per_booking() {
    let Some(w) = World::new().await else {
        return;
    };
    let first = w.create(welcome()).await;
    let (guest, booking) = w.request(1).await;
    w.confirm(booking).await;
    w.pay(booking, "succeeded").await;

    let racers: Vec<_> = (0..6)
        .map(|_| {
            let automatic = w.automatic.clone();
            tokio::spawn(async move { automatic.send_due().await.expect("send due") })
        })
        .collect();
    let mut sent = 0;
    for racer in racers {
        sent += racer.await.expect("join racer");
    }
    assert_eq!(sent, 1, "concurrent runs");

    let thread = w.thread(guest).await;
    assert_eq!(thread.len(), 1);
    assert_eq!(thread[0].body, "Hi Maria S., welcome.");
    assert_eq!(thread[0].sender_role, messages::Role::Host);
    assert!(thread[0].automatic && !thread[0].private);
    let threads = w.messages.list(guest).await.expect("list threads");
    assert_eq!(threads[0].unread_count, 1);

    let mut changed = welcome();
    changed.body = "Edited".to_owned();
    w.automatic
        .update(w.host, Some(w.listing), first.id, changed)
        .await
        .expect("update");
    w.messages
        .delete(w.host, threads[0].id, thread[0].id)
        .await
        .expect("delete sent message");
    assert_eq!(w.send().await, 0);

    let (second_guest, second) = w.request(4).await;
    w.confirm(second).await;
    w.pay(second, "succeeded").await;
    assert_eq!(w.send().await, 1);
    let thread = w.thread(second_guest).await;
    assert_eq!(thread.len(), 1);
    assert_eq!(thread[0].body, "Edited");
}

#[tokio::test]
async fn switched_off_messages_stay_quiet() {
    let Some(w) = World::new().await else {
        return;
    };
    let mut off = welcome();
    off.enabled = false;
    w.create(off).await;
    let (_, booking) = w.request(1).await;
    w.confirm(booking).await;
    w.pay(booking, "succeeded").await;
    assert_eq!(w.send().await, 0);
}

#[tokio::test]
async fn check_in_details_reach_only_the_parties_and_close_at_checkout() {
    let Some(w) = World::new().await else {
        return;
    };
    w.create(steps()).await;
    let (guest, booking) = w.request(1).await;
    w.confirm(booking).await;
    w.pay(booking, "succeeded").await;
    w.end_free_cancellation(booking).await;
    w.sweep().await;
    assert!(
        w.thread(guest).await.iter().all(|message| !message.private),
        "sent before the host saved any entry instructions"
    );
    w.save_guide(w.listing, "4821").await;
    w.sweep().await;

    let want = "Keys are in the blue box\nCode: 4821";
    for viewer in [guest, w.host] {
        let got = w.private(viewer).await;
        assert_eq!(got.details, want);
        assert_eq!(got.body, PRIVATE_NOTICE);
    }
    w.save_guide(w.listing, "9900").await;
    assert!(w.private(guest).await.details.contains("9900"));

    for leak in [
        "SELECT count(*) FROM app.messages WHERE body LIKE '%blue box%' OR body LIKE '%4821%'",
        "SELECT count(*) FROM app.conversations WHERE last_message_preview LIKE '%blue box%' OR last_message_preview LIKE '%4821%'",
        "SELECT count(*) FROM app.notifications WHERE body LIKE '%blue box%' OR body LIKE '%4821%'",
    ] {
        assert_eq!(w.count(guest, leak, &[]).await, 0, "{leak}");
    }
    let private_bodies = "SELECT count(*) FROM app.message_private_bodies";
    for viewer in [w.stranger, w.other_host] {
        assert_eq!(w.count(viewer, private_bodies, &[]).await, 0);
    }

    sqlx::query(
        "INSERT INTO app.booking_stays (booking_id, guest_id, checked_in_at, checked_out_at) VALUES ($1, $2, now(), now())",
    )
    .bind(booking)
    .bind(guest)
    .execute(&w.superuser)
    .await
    .expect("check out");
    let got = w.private(guest).await;
    assert_eq!(got.details, "");
    assert_eq!(got.body, PRIVATE_NOTICE);
    assert_ne!(w.private(w.host).await.details, "");

    w.administer(
        "DELETE FROM app.booking_stays WHERE booking_id = $1",
        booking,
    )
    .await;
    w.administer(
        "UPDATE app.bookings SET status = 'cancelled' WHERE id = $1",
        booking,
    )
    .await;
    assert_eq!(w.private(guest).await.details, "");
    assert_eq!(w.count(guest, private_bodies, &[]).await, 0);
}

#[tokio::test]
async fn a_typed_entry_code_is_treated_as_private() {
    let Some(w) = World::new().await else {
        return;
    };
    w.save_guide(w.listing, "4821").await;
    let mut typed = welcome();
    typed.body = "Your code is 4821.".to_owned();
    w.create(typed.clone()).await;
    let (guest, booking) = w.request(1).await;
    w.confirm(booking).await;
    w.pay(booking, "succeeded").await;
    w.end_free_cancellation(booking).await;
    w.send().await;
    let thread = w.thread(guest).await;
    assert_eq!(thread.len(), 1);
    assert!(thread[0].private);
    assert_eq!(thread[0].body, PRIVATE_NOTICE);
    assert_eq!(thread[0].details, typed.body);
}

#[tokio::test]
async fn a_far_future_booking_does_not_receive_check_in_details_early() {
    let Some(w) = World::new().await else {
        return;
    };
    w.save_guide(w.listing, "4821").await;
    let mut early = steps();
    early.trigger = Trigger::BOOKING_CONFIRMED;
    w.create(early).await;
    let (_, booking) = w.request(30).await;
    w.confirm(booking).await;
    w.pay(booking, "succeeded").await;
    assert_eq!(w.send().await, 0);
}

#[tokio::test]
async fn a_last_minute_booking_waits_for_free_cancellation_to_end_before_sharing_the_code() {
    let Some(w) = World::new().await else {
        return;
    };
    w.save_guide(w.listing, "4821").await;
    w.create(steps()).await;
    let (_, booking) = w.request(1).await;
    w.confirm(booking).await;
    w.administer(
        "UPDATE app.bookings SET decided_at = now() WHERE id = $1",
        booking,
    )
    .await;
    w.pay(booking, "succeeded").await;
    assert_eq!(w.send().await, 0);
}

#[tokio::test]
async fn nobody_can_forge_an_automatic_message() {
    let Some(w) = World::new().await else {
        return;
    };
    let (guest, booking) = w.request(1).await;
    let conversation = w
        .messages
        .open(
            guest,
            OpenTarget {
                booking_id: booking,
                ..OpenTarget::default()
            },
        )
        .await
        .expect("open conversation");
    let forged = w
        .execute_as(
            guest,
            "INSERT INTO app.messages (id, conversation_id, sender_id, body, created_at, automatic)
		 VALUES (gen_random_uuid(), $1, $2, 'fake', now(), true)",
            &[conversation.id, guest],
        )
        .await;
    assert!(
        forged.is_err(),
        "a guest marked their own message automatic"
    );
    let record = w
        .execute_as(
            guest,
            "INSERT INTO app.booking_auto_messages (booking_id, auto_message_id) VALUES ($1, gen_random_uuid())",
            &[booking],
        )
        .await;
    assert!(record.is_err(), "a guest wrote a delivery record");
}

#[tokio::test]
async fn one_set_of_messages_reaches_every_listing_the_host_has() {
    let Some(w) = World::new().await else {
        return;
    };
    let second = w.second_listing().await;
    w.create_for_host(welcome()).await;
    let (first_guest, first_booking) = w.paid_stay(w.listing, 1).await;
    let (second_guest, second_booking) = w.paid_stay(second, 1).await;
    assert_ne!(first_booking, second_booking);
    assert_eq!(w.send().await, 2);
    for guest in [first_guest, second_guest] {
        assert!(w.has_welcome(guest, "Hi Maria S., welcome.").await);
    }
    let later = w.second_listing().await;
    let (later_guest, _) = w.paid_stay(later, 1).await;
    assert_eq!(w.send().await, 1);
    assert!(w.has_welcome(later_guest, "Hi Maria S., welcome.").await);
}

#[tokio::test]
async fn each_listing_quotes_its_own_door_code_and_skips_when_it_has_none() {
    let Some(w) = World::new().await else {
        return;
    };
    let second = w.second_listing().await;
    let third = w.second_listing().await;
    w.create_for_host(door_code()).await;
    w.save_guide(w.listing, "4821").await;
    w.save_guide(second, "7733").await;
    let (first_guest, _) = w.paid_stay(w.listing, 1).await;
    let (second_guest, _) = w.paid_stay(second, 1).await;
    let (third_guest, _) = w.paid_stay(third, 1).await;
    w.sweep().await;
    let first = w.private_details(first_guest).await;
    assert!(first.contains("4821") && !first.contains("7733"), "{first}");
    let other = w.private_details(second_guest).await;
    assert!(other.contains("7733") && !other.contains("4821"), "{other}");
    assert_eq!(w.automatic_messages(third_guest).await, 0);

    w.save_guide(third, "").await;
    w.sweep().await;
    assert_eq!(w.automatic_messages(third_guest).await, 0);

    w.save_guide(third, "5150").await;
    w.sweep().await;
    assert!(w.private_details(third_guest).await.contains("5150"));
}

#[tokio::test]
async fn a_listings_own_message_replaces_the_host_wide_one_for_the_same_moment() {
    let Some(w) = World::new().await else {
        return;
    };
    let second = w.second_listing().await;
    w.create_for_host(welcome()).await;
    let mut own = welcome();
    own.body = "Special welcome.".to_owned();
    w.create(own).await;
    let (first_guest, _) = w.paid_stay(w.listing, 1).await;
    let (second_guest, _) = w.paid_stay(second, 1).await;
    assert_eq!(w.send().await, 2);
    assert!(w.has_welcome(first_guest, "Special welcome.").await);
    assert!(!w.has_welcome(first_guest, "Hi Maria S., welcome.").await);
    assert!(w.has_welcome(second_guest, "Hi Maria S., welcome.").await);
    assert!(!w.has_welcome(second_guest, "Special welcome.").await);
}

#[tokio::test]
async fn only_the_host_can_see_or_change_their_host_wide_messages() {
    let Some(w) = World::new().await else {
        return;
    };
    let mine = w.create_for_host(welcome()).await;
    for intruder in [w.other_host, w.stranger] {
        let overview = w.automatic.overview(intruder, None).await.expect("read");
        assert!(overview.messages.is_empty());
        let updated = w.automatic.update(intruder, None, mine.id, steps()).await;
        assert!(
            matches!(updated, Err(Error::MessageNotFound)),
            "{updated:?}"
        );
        let deleted = w.automatic.delete(intruder, None, mine.id).await;
        assert!(
            matches!(deleted, Err(Error::MessageNotFound)),
            "{deleted:?}"
        );
        assert_eq!(w.count(intruder, SEEN_ROWS, &[mine.id]).await, 0);
    }
    let overview = w
        .automatic
        .overview(w.host, None)
        .await
        .expect("host overview");
    assert_eq!(overview.messages.len(), 1);
    assert_eq!(overview.messages[0].listing_id, None);
    w.automatic
        .delete(w.host, None, mine.id)
        .await
        .expect("delete own");
}

#[tokio::test]
async fn a_host_holds_at_most_ten_host_wide_messages() {
    let Some(w) = World::new().await else {
        return;
    };
    for _ in 0..MAX_PER_LISTING {
        w.create_for_host(welcome()).await;
    }
    let eleventh = w.automatic.create(w.host, None, welcome()).await;
    assert!(matches!(eleventh, Err(Error::TooMany)), "{eleventh:?}");
    w.create(welcome()).await;
}

#[tokio::test]
async fn a_host_wide_message_cannot_be_placed_on_another_hosts_listing() {
    let Some(w) = World::new().await else {
        return;
    };
    let on_listing = w
        .execute_as(w.other_host, FORGED_ON_LISTING, &[w.listing, w.other_host])
        .await;
    assert!(on_listing.is_err(), "inserted on someone else's listing");
    let for_someone_else = w
        .execute_as(
            w.other_host,
            "INSERT INTO app.listing_auto_messages (id, listing_id, host_id, name, trigger, body, private, enabled, active_since, created_at, updated_at)
		 VALUES (gen_random_uuid(), NULL, $1, 'x', 'check_in_day', 'x', false, true, now(), now(), now())",
            &[w.host],
        )
        .await;
    assert!(
        for_someone_else.is_err(),
        "inserted a host-wide message for someone else"
    );
}
