use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use chrono::{DateTime, Days, NaiveDate, Utc};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use sqlx::PgPool;
use uuid::Uuid;

use super::super::*;
use super::host_money::HostMoney;
use crate::bookings::{
    self, Booking, BookingEvent, BookingService, CreateBookingInput, PostgresBookingStore, Status,
};
use crate::cancellations::{self, CancellationService, PostgresCancellationStore};
use crate::host_payouts::{self, EventReceiver, Feed};
use crate::listings::{
    Address, Amenity, CreateListingInput, ListingService, ListingType, MediaStore,
    PostgresListingStore, PropertyType,
};
use crate::stripe_api::Client;
use crate::stripe_api::fake_stripe::{Answer, FakeStripe, Received, reply};
use crate::testing;

const PLATFORM_SECRET: &str = "whsec_platform";
const WEB_URL: &str = "https://app.example.com";
const TWO_NIGHTS: u64 = 2;
pub const STAY_CENTS: i64 = 40_000;
pub const FEE_CENTS: i64 = 4_030;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureAnswer {
    LostAfterTheCharge,
    LostBeforeTheCharge,
    TryAgainLater,
    Refused,
    RefusedAndHoldLost,
    HoldGone,
}

#[derive(Debug, Clone)]
pub struct Session {
    pub booking_id: String,
    pub status: &'static str,
    pub form: HashMap<String, String>,
}

#[derive(Debug, Clone)]
pub(super) struct Intent {
    pub(super) booking_id: String,
    pub(super) status: &'static str,
    charged_at: Option<i64>,
}

#[derive(Default)]
pub struct World {
    pub sessions: HashMap<String, Session>,
    pub(super) intents: HashMap<String, Intent>,
    answered: HashMap<String, (u16, String)>,
    pub captures: VecDeque<CaptureAnswer>,
    pub charges: usize,
    pub refuse_checkout: bool,
    pub host_paused: bool,
    pub charge_details_late: bool,
    pub down: bool,
    pub host: HostMoney,
}

fn intent_id(session_id: &str) -> String {
    session_id.replace("cs_", "pi_")
}

pub(super) fn refusal(status: u16, code: &str) -> (u16, String) {
    let kind = if status == 402 {
        "card_error"
    } else {
        "invalid_request_error"
    };
    (
        status,
        json!({ "error": { "type": kind, "code": code, "message": "refused" } }).to_string(),
    )
}

impl World {
    pub fn session_of(&self, booking_id: Uuid) -> (String, Session) {
        self.sessions
            .iter()
            .find(|(_, session)| session.booking_id == booking_id.to_string())
            .map(|(id, session)| (id.clone(), session.clone()))
            .expect("a checkout session for the booking")
    }

    fn intent_mut(&mut self, booking_id: Uuid) -> &mut Intent {
        let (session_id, _) = self.session_of(booking_id);
        self.intents
            .get_mut(&intent_id(&session_id))
            .expect("a payment for the booking")
    }

    pub fn place_hold(&mut self, booking_id: Uuid) {
        let (session_id, _) = self.session_of(booking_id);
        self.sessions.get_mut(&session_id).unwrap().status = "complete";
        self.intents.insert(
            intent_id(&session_id),
            Intent {
                booking_id: booking_id.to_string(),
                status: "requires_capture",
                charged_at: None,
            },
        );
    }

    pub fn end_session(&mut self, booking_id: Uuid) {
        let (session_id, _) = self.session_of(booking_id);
        self.sessions.get_mut(&session_id).unwrap().status = "expired";
    }

    pub fn charge(&mut self, booking_id: Uuid) {
        self.charge_at(booking_id, Utc::now());
    }

    pub fn charge_at(&mut self, booking_id: Uuid, moment: DateTime<Utc>) {
        let intent = self.intent_mut(booking_id);
        intent.status = "succeeded";
        intent.charged_at = Some(moment.timestamp());
        self.charges += 1;
    }

    pub fn move_intent(&mut self, booking_id: Uuid, status: &'static str) {
        self.intent_mut(booking_id).status = status;
    }

    pub fn intent_status(&mut self, booking_id: Uuid) -> &'static str {
        self.intent_mut(booking_id).status
    }

    fn intent_json(&self, id: &str) -> Value {
        let intent = &self.intents[id];
        let suffix = id.trim_start_matches("pi_");
        let shown = intent.charged_at.filter(|_| !self.charge_details_late);
        json!({
            "id": id,
            "status": intent.status,
            "metadata": { "booking_id": intent.booking_id },
            "latest_charge": {
                "id": format!("ch_{suffix}"),
                "created": 1,
                "transfer": shown.map(|_| format!("tr_{suffix}")),
                "balance_transaction": shown.map(|seconds| json!({ "created": seconds }))
            }
        })
    }

    fn session_json(&self, id: &str) -> Value {
        let session = &self.sessions[id];
        let paid = self.intents.contains_key(&intent_id(id));
        json!({
            "id": id,
            "status": session.status,
            "url": (session.status == "open").then(|| format!("https://checkout.stripe.com/c/{id}")),
            "metadata": { "booking_id": session.booking_id },
            "payment_intent": paid.then(|| self.intent_json(&intent_id(id)))
        })
    }

    fn open_session(&mut self, body: &str) -> (u16, String) {
        if self.refuse_checkout {
            return refusal(400, "parameter_invalid");
        }
        let form: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
            .into_owned()
            .collect();
        let id = format!("cs_{}", Uuid::new_v4().simple());
        self.sessions.insert(
            id.clone(),
            Session {
                booking_id: form["metadata[booking_id]"].clone(),
                status: "open",
                form,
            },
        );
        (200, self.session_json(&id).to_string())
    }

    fn end_open_session(&mut self, id: &str) -> (u16, String) {
        match self.sessions.get_mut(id) {
            Some(session) if session.status == "open" => {
                session.status = "expired";
                (200, self.session_json(id).to_string())
            }
            _ => refusal(400, "checkout_session_not_open"),
        }
    }

    fn change_intent(&mut self, id: &str, action: &str) -> Option<(u16, String)> {
        let Some(intent) = self.intents.get_mut(id) else {
            return Some(refusal(404, "resource_missing"));
        };
        if intent.status != "requires_capture" {
            return Some(refusal(400, "payment_intent_unexpected_state"));
        }
        if action == "cancel" {
            intent.status = "canceled";
            return Some((200, self.intent_json(id).to_string()));
        }
        if self.host_paused {
            return Some(refusal(400, "insufficient_capabilities_for_transfer"));
        }
        let answer = self.captures.pop_front();
        match answer {
            Some(CaptureAnswer::LostBeforeTheCharge) => return None,
            Some(CaptureAnswer::TryAgainLater) => return Some(refusal(402, "processing_error")),
            Some(CaptureAnswer::Refused) => return Some(refusal(402, "card_declined")),
            Some(CaptureAnswer::RefusedAndHoldLost) => {
                intent.status = "requires_payment_method";
                return Some(refusal(402, "card_declined"));
            }
            Some(CaptureAnswer::HoldGone) => {
                intent.status = "canceled";
                return Some(refusal(400, "charge_expired_for_capture"));
            }
            Some(CaptureAnswer::LostAfterTheCharge) | None => {}
        }
        intent.status = "succeeded";
        intent.charged_at = Some(Utc::now().timestamp());
        self.charges += 1;
        (answer.is_none()).then(|| (200, self.intent_json(id).to_string()))
    }

    fn answer(&mut self, request: &Received) -> Answer {
        if self.down {
            return reply(503, "{}");
        }
        let key = request.header("idempotency-key").to_owned();
        if let Some((status, body)) = self.answered.get(&key).filter(|_| !key.is_empty()) {
            return reply(*status, body.clone());
        }
        if let Some(answer) = self.host_side(request) {
            return answer;
        }
        let path = request.target.split('?').next().unwrap_or_default();
        let parts: Vec<&str> = path.trim_start_matches("/v1/").split('/').collect();
        let answered = match (request.method.as_str(), parts.as_slice()) {
            ("POST", ["checkout", "sessions"]) => Some(self.open_session(&request.body)),
            ("POST", ["checkout", "sessions", id, "expire"]) => Some(self.end_open_session(id)),
            ("GET", ["checkout", "sessions", id]) if self.sessions.contains_key(*id) => {
                Some((200, self.session_json(id).to_string()))
            }
            ("GET", ["payment_intents", id]) if self.intents.contains_key(*id) => {
                Some((200, self.intent_json(id).to_string()))
            }
            ("POST", ["payment_intents", id, action @ ("capture" | "cancel")]) => {
                self.change_intent(id, action)
            }
            _ => Some(refusal(404, "resource_missing")),
        };
        let Some((status, body)) = answered else {
            return Answer::Drop;
        };
        if !key.is_empty() {
            self.answered.insert(key, (status, body.clone()));
        }
        reply(status, body)
    }
}

#[derive(Default)]
pub struct Outside {
    told: Mutex<Vec<(Uuid, String)>>,
    pub saved_card_charges: Mutex<Vec<Uuid>>,
}

impl Outside {
    pub fn told(&self, account_id: Uuid) -> Vec<String> {
        self.told
            .lock()
            .unwrap()
            .iter()
            .filter(|(told, _)| *told == account_id)
            .map(|(_, status)| status.clone())
            .collect()
    }
}

impl bookings::Publisher for Outside {
    fn publish(&self, account_id: Uuid, _: &str, event: &BookingEvent) {
        let status = event.status.as_str().to_owned();
        self.told.lock().unwrap().push((account_id, status));
    }
}

impl cancellations::Publisher for Outside {
    fn publish(&self, account_id: Uuid, _: &str, event: &cancellations::Event) {
        if let cancellations::Event::Booking(event) = event {
            self.told
                .lock()
                .unwrap()
                .push((account_id, event.status.clone()));
        }
    }
}

#[async_trait]
impl bookings::HostFees for Outside {
    async fn charge(&self, _: Uuid, booking_id: Uuid, _: i64, _: &str) -> anyhow::Result<()> {
        self.saved_card_charges.lock().unwrap().push(booking_id);
        Ok(())
    }

    async fn ready(&self, _: Uuid) -> anyhow::Result<bool> {
        Ok(false)
    }
}

pub struct Setup {
    pub pool: PgPool,
    pub admin: PgPool,
    pub stripe: FakeStripe,
    pub outside: Arc<Outside>,
    pub host_id: Uuid,
    pub guest_id: Uuid,
    pub listing_id: Uuid,
    world: Arc<Mutex<World>>,
}

async fn priced_listing(pool: &PgPool, admin: &PgPool, host_id: Uuid) -> Uuid {
    let store = PostgresListingStore::new(pool.clone());
    let listing_id = ListingService::new(Arc::new(store.clone()))
        .create_listing(
            host_id,
            CreateListingInput {
                title: "Paid House".to_owned(),
                description: "A complete listing used by the guest payment tests.".to_owned(),
                address: Address {
                    line1: format!("1 Paid Way {}", testing::unique_street_code()),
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
        .id;
    sqlx::query("UPDATE app.listings SET status = 'published' WHERE id = $1")
        .bind(listing_id)
        .execute(admin)
        .await
        .unwrap();
    store
        .set_price(host_id, listing_id, STAY_CENTS / TWO_NIGHTS as i64)
        .await
        .expect("set price");
    listing_id
}

fn day(days_ahead: u64) -> NaiveDate {
    Utc::now().date_naive() + Days::new(days_ahead)
}

impl Setup {
    pub async fn start() -> Option<Self> {
        let pool = testing::pool().await?;
        let admin = testing::superuser_pool().await?;
        let host_id = testing::signed_up_account(&pool).await;
        let guest_id = testing::signed_up_account(&pool).await;
        let listing_id = priced_listing(&pool, &admin, host_id).await;
        sqlx::query(
            "INSERT INTO app.host_stripe_accounts
                 (host_id, account_id, transfers_status, payouts_status, details_needed, manual_payouts_set)
             VALUES ($1, $2, 'active', 'active', false, true)",
        )
        .bind(host_id)
        .bind(format!("acct_{}", host_id.simple()))
        .execute(&admin)
        .await
        .unwrap();
        let world = Arc::new(Mutex::new(World::default()));
        let shared = world.clone();
        let stripe =
            FakeStripe::start(move |request, _| shared.lock().unwrap().answer(request)).await;
        Some(Self {
            pool,
            admin,
            stripe,
            outside: Arc::new(Outside::default()),
            host_id,
            guest_id,
            listing_id,
            world,
        })
    }

    pub fn world(&self) -> MutexGuard<'_, World> {
        self.world.lock().unwrap()
    }

    pub fn switch(&self, on: bool) -> host_payouts::GuestPayments {
        let host_id = self.host_id.to_string();
        host_payouts::GuestPayments::from_lookup(
            |name| match name {
                "GUEST_PAYMENTS_ENABLED" => on.to_string(),
                "GUEST_PAYMENTS_HOSTS" => host_id.clone(),
                "APP_WEB_URL" => WEB_URL.to_owned(),
                _ => String::new(),
            },
            "sk_test_fake",
        )
    }

    pub fn service_when(&self, on: bool) -> Service {
        self.service_with(on, true)
    }

    pub fn service_with(&self, on: bool, may_use_stripe: bool) -> Service {
        let mut client = Client::new("sk_test_fake".to_owned());
        client.set_base_url(&self.stripe.url);
        client.set_max_network_retries(0);
        Service::new(
            PostgresStore::new(self.pool.clone()),
            StripeGateway::new(&client, WEB_URL),
            self.switch(on),
            self.outside.clone(),
            may_use_stripe,
        )
    }

    pub fn service(&self) -> Service {
        self.service_when(true)
    }

    pub fn bookings_when(&self, on: bool) -> BookingService {
        self.bookings_with(self.service_when(on))
    }

    pub fn bookings_with(&self, payments: Service) -> BookingService {
        let store = Arc::new(PostgresBookingStore::new(self.pool.clone()));
        BookingService::new(store.clone())
            .with_details(store)
            .with_publisher(self.outside.clone())
            .with_host_fees(self.outside.clone())
            .with_guest_payments(Arc::new(payments))
    }

    pub fn bookings(&self) -> BookingService {
        self.bookings_when(true)
    }

    pub fn cancellations(&self) -> CancellationService {
        CancellationService::new(
            Arc::new(PostgresCancellationStore::new(self.pool.clone())),
            self.outside.clone(),
        )
        .with_guest_payments(Arc::new(self.service()))
    }

    pub fn receiver(&self) -> Arc<EventReceiver> {
        Arc::new(
            EventReceiver::new(
                host_payouts::PostgresStore::new(self.pool.clone()),
                vec![(Feed::Platform, PLATFORM_SECRET.to_owned())],
                false,
            )
            .with_handler(Arc::new(self.service())),
        )
    }

    pub fn stay(&self, days_ahead: u64) -> CreateBookingInput {
        CreateBookingInput {
            listing_id: self.listing_id,
            starts_on: day(days_ahead),
            ends_on: day(days_ahead + TWO_NIGHTS),
            expected_total_cents: Some(STAY_CENTS),
            can_take_payment: true,
        }
    }

    pub async fn start_paying(&self, days_ahead: u64) -> Booking {
        self.bookings()
            .create_booking(self.guest_id, self.stay(days_ahead))
            .await
            .expect("start paying")
    }

    pub async fn request(&self, days_ahead: u64) -> Uuid {
        let booking_id = self.start_paying(days_ahead).await.id;
        self.world().place_hold(booking_id);
        self.service().settle(booking_id, false).await.unwrap();
        assert_eq!(self.statuses(booking_id).await, ("requested", "held"));
        booking_id
    }

    pub async fn paid(&self, days_ahead: u64) -> Uuid {
        let booking_id = self.request(days_ahead).await;
        self.bookings()
            .approve(self.host_id, booking_id)
            .await
            .expect("approve");
        assert_eq!(self.statuses(booking_id).await, ("confirmed", "paid"));
        booking_id
    }

    pub async fn end_the_stay(&self, booking_id: Uuid) {
        self.run(
            "UPDATE app.bookings SET starts_on = current_date - 7, ends_on = current_date - 5 WHERE id = $1",
            booking_id,
        )
        .await;
        sqlx::query("SELECT count(*) FROM app.complete_finished_stays(500)")
            .execute(&self.pool)
            .await
            .unwrap();
    }

    pub async fn row(&self, booking_id: Uuid) -> Value {
        sqlx::query_scalar(
            "SELECT to_jsonb(p) || jsonb_build_object(
                 'booking_status', b.status,
                 'requested_at', b.requested_at,
                 'cancelled_by', (SELECT c.cancelled_by FROM app.booking_cancellations c WHERE c.booking_id = b.id))
             FROM app.guest_payments p JOIN app.bookings b ON b.id = p.booking_id
             WHERE p.booking_id = $1",
        )
        .bind(booking_id)
        .fetch_one(&self.admin)
        .await
        .unwrap()
    }

    pub async fn settled_row(&self, booking_id: Uuid) -> Value {
        let mut row = self.row(booking_id).await;
        for changing in ["checked_at", "last_error"] {
            row.as_object_mut().unwrap().remove(changing);
        }
        row
    }

    pub async fn statuses(&self, booking_id: Uuid) -> (&'static str, &'static str) {
        let row = self.row(booking_id).await;
        let booking = Status::parse(row["booking_status"].as_str().unwrap()).unwrap();
        let payment = PaymentStatus::parse(row["status"].as_str().unwrap()).unwrap();
        (booking.as_str(), payment.as_str())
    }

    pub async fn until(&self, booking_id: Uuid, wanted: (&'static str, &'static str)) {
        for _ in 0..200 {
            if self.statuses(booking_id).await == wanted {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!(
            "wanted {wanted:?}, but the payment is {}",
            self.row(booking_id).await
        );
    }

    pub async fn run(&self, statement: &'static str, id: Uuid) {
        sqlx::query(statement)
            .bind(id)
            .execute(&self.admin)
            .await
            .unwrap_or_else(|error| panic!("{statement}: {error}"));
    }

    pub async fn make_team_member(&self) -> Uuid {
        let team_member = testing::signed_up_account(&self.pool).await;
        self.run(
            "INSERT INTO app.admin_accounts (account_id, email) VALUES ($1, $1::text || '@example.com')",
            team_member,
        )
        .await;
        team_member
    }

    pub async fn ban(&self, account_id: Uuid) {
        self.run(
            "INSERT INTO app.account_bans (id, account_id, account_name, reason, banned_by)
             SELECT gen_random_uuid(), $1, 'Member', 'A test ban', a.id
             FROM app.accounts a WHERE a.id <> $1 LIMIT 1",
            account_id,
        )
        .await;
    }

    pub fn calls(&self, method: &str, ending: &str) -> usize {
        self.stripe
            .received()
            .iter()
            .filter(|request| {
                let path = request.target.split('?').next().unwrap_or_default();
                request.method == method && path.ends_with(ending)
            })
            .count()
    }

    pub async fn deliver(
        &self,
        receiver: &Arc<EventReceiver>,
        event_id: &str,
        kind: &str,
        booking_id: Uuid,
    ) -> StatusCode {
        let session_id = self.world().session_of(booking_id).0;
        let object_id = if kind.starts_with("checkout.session.") {
            session_id
        } else {
            intent_id(&session_id)
        };
        self.deliver_signed(receiver, PLATFORM_SECRET, event_id, kind, &object_id)
            .await
    }

    pub async fn deliver_signed(
        &self,
        receiver: &Arc<EventReceiver>,
        secret: &str,
        event_id: &str,
        kind: &str,
        object_id: &str,
    ) -> StatusCode {
        let body = json!({
            "id": event_id,
            "object": "event",
            "type": kind,
            "livemode": false,
            "data": { "object": { "id": object_id } }
        })
        .to_string();
        let signed_at = Utc::now().timestamp();
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(format!("{signed_at}.{body}").as_bytes());
        let signature = format!(
            "t={signed_at},v1={}",
            hex::encode(mac.finalize().into_bytes())
        );
        let mut headers = HeaderMap::new();
        headers.insert(
            "stripe-signature",
            HeaderValue::from_str(&signature).unwrap(),
        );
        host_payouts::webhook(State(receiver.clone()), headers, Body::from(body))
            .await
            .status()
    }
}
