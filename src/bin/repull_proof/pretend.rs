use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::Context;
use chrono::{Datelike, Days, NaiveDate, Utc, Weekday};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::fake_repull::{FakeNight, FakePlace, FakeRepull, FakeReservation};
use crate::fake_stripe::{Answer, FakeStripe, Received, reply};
use crate::limits::PLACE_NAMES;

const NIGHTS_SEEDED: u64 = 365;
const OLD_STAY_STARTS_IN: u64 = 90;
const OLD_STAY_NIGHTS: u64 = 4;
const WEEKNIGHT: f64 = 140.0;
const WEEKEND_NIGHT: f64 = 175.5;

struct Hold {
    booking_id: Uuid,
    status: &'static str,
    charged_at: Option<i64>,
    charges: usize,
}

#[derive(Default)]
struct Money {
    pages: HashMap<String, Uuid>,
    holds: HashMap<String, Hold>,
    answered: HashMap<String, (u16, String)>,
}

fn payment_of(page: &str) -> String {
    page.replace("cs_", "pi_")
}

fn refusal(code: &str) -> (u16, String) {
    let body = json!({
        "error": { "type": "invalid_request_error", "code": code, "message": "refused" }
    });
    (400, body.to_string())
}

impl Money {
    fn payment(&self, id: &str) -> Option<Value> {
        let hold = self.holds.get(id)?;
        let suffix = id.trim_start_matches("pi_");
        Some(json!({
            "id": id,
            "status": hold.status,
            "metadata": { "booking_id": hold.booking_id },
            "latest_charge": {
                "id": format!("ch_{suffix}"),
                "created": 1,
                "transfer": hold.charged_at.map(|_| format!("tr_{suffix}")),
                "balance_transaction": hold.charged_at.map(|seconds| json!({ "created": seconds }))
            }
        }))
    }

    fn page(&self, id: &str) -> Option<Value> {
        let booking_id = self.pages.get(id)?;
        let payment = self.payment(&payment_of(id));
        let open = payment.is_none();
        Some(json!({
            "id": id,
            "status": if open { "open" } else { "complete" },
            "url": open.then(|| format!("https://checkout.stripe.com/c/{id}")),
            "metadata": { "booking_id": booking_id },
            "payment_intent": payment
        }))
    }

    fn open_page(&mut self, body: &str) -> Option<Value> {
        let (_, booking_id) = url::form_urlencoded::parse(body.as_bytes())
            .find(|(name, _)| name == "metadata[booking_id]")?;
        let id = format!("cs_{}", Uuid::new_v4().simple());
        self.pages.insert(id.clone(), booking_id.parse().ok()?);
        self.page(&id)
    }

    fn finish(&mut self, id: &str, capture: bool) -> Option<(u16, String)> {
        let hold = self.holds.get_mut(id)?;
        if hold.status != "requires_capture" {
            return Some(refusal("payment_intent_unexpected_state"));
        }
        if capture {
            hold.status = "succeeded";
            hold.charged_at = Some(Utc::now().timestamp());
            hold.charges += 1;
        } else {
            hold.status = "canceled";
        }
        Some((200, self.payment(id)?.to_string()))
    }

    fn answer(&mut self, request: &Received) -> Option<(u16, String)> {
        let key = request.header("idempotency-key").to_owned();
        if let Some(answer) = self.answered.get(&key).filter(|_| !key.is_empty()) {
            return Some(answer.clone());
        }
        let path = request.target.split('?').next().unwrap_or_default();
        let parts: Vec<&str> = path.trim_start_matches("/v1/").split('/').collect();
        let found = |record: Option<Value>| record.map(|record| (200, record.to_string()));
        let answer = match (request.method.as_str(), parts.as_slice()) {
            ("POST", ["checkout", "sessions"]) => found(self.open_page(&request.body)),
            ("GET", ["checkout", "sessions", id]) => found(self.page(id)),
            ("GET", ["payment_intents", id]) => found(self.payment(id)),
            ("POST", ["payment_intents", id, "capture"]) => self.finish(id, true),
            ("POST", ["payment_intents", id, "cancel"]) => self.finish(id, false),
            _ => None,
        }?;
        if !key.is_empty() {
            self.answered.insert(key, answer.clone());
        }
        Some(answer)
    }
}

pub struct PretendStripe {
    server: FakeStripe,
    money: Arc<Mutex<Money>>,
}

fn records(money: &Mutex<Money>) -> MutexGuard<'_, Money> {
    money.lock().expect("the pretend Stripe's records")
}

impl PretendStripe {
    pub async fn start() -> Self {
        let money = Arc::new(Mutex::new(Money::default()));
        let shared = money.clone();
        let server = FakeStripe::start(move |request, _| match records(&shared).answer(request) {
            Some((status, body)) => reply(status, body),
            None => Answer::Drop,
        })
        .await;
        Self { server, money }
    }

    pub fn url(&self) -> &str {
        &self.server.url
    }

    pub fn calls(&self) -> usize {
        self.server.received().len()
    }

    pub fn place_hold(&self, booking_id: Uuid) -> anyhow::Result<()> {
        let mut money = records(&self.money);
        let page = money
            .pages
            .iter()
            .find(|(_, paid_for)| **paid_for == booking_id)
            .map(|(id, _)| payment_of(id))
            .context("no payment page was opened for the booking")?;
        money.holds.insert(
            page,
            Hold {
                booking_id,
                status: "requires_capture",
                charged_at: None,
                charges: 0,
            },
        );
        Ok(())
    }

    pub fn payment(&self, booking_id: Uuid) -> anyhow::Result<(&'static str, usize)> {
        records(&self.money)
            .holds
            .values()
            .find(|hold| hold.booking_id == booking_id)
            .map(|hold| (hold.status, hold.charges))
            .context("the pretend Stripe has no payment for the booking")
    }
}

fn price_of(night: NaiveDate) -> f64 {
    match night.weekday() {
        Weekday::Fri | Weekday::Sat => WEEKEND_NIGHT,
        _ => WEEKNIGHT,
    }
}

pub async fn start_repull() -> FakeRepull {
    let fake = FakeRepull::start().await;
    let today = Utc::now().date_naive();
    let place_id = Utc::now().timestamp_millis();
    let nights: BTreeMap<NaiveDate, FakeNight> = today
        .iter_days()
        .take(NIGHTS_SEEDED as usize)
        .map(|night| {
            let price = price_of(night);
            (night, FakeNight { open: true, price })
        })
        .collect();
    let hidden_since_the_last_run = FakePlace {
        name: PLACE_NAMES[0].to_owned(),
        active: false,
        currency: "USD",
        checks_dates: false,
        nights,
    };
    let check_in = today + Days::new(OLD_STAY_STARTS_IN);
    let check_out = check_in + Days::new(OLD_STAY_NIGHTS);
    let old_stay = FakeReservation::from_airbnb(place_id, check_in, check_out);
    {
        let mut world = fake.world();
        world.places.insert(place_id, hidden_since_the_last_run);
        world.reservations.insert(place_id, old_stay);
    }
    fake
}
