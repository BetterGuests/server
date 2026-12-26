use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use chrono::Utc;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::super::events::Refusal;
use super::super::signature::sign;
use super::super::*;
use crate::stripe_api::Client;
use crate::stripe_api::fake_stripe::{Answer, FakeStripe, Received, reply};
use crate::testing;

pub const ACCOUNTS_SECRET: &str = "whsec_accounts";
pub const WEB_URL: &str = "https://app.example.com";
pub const LINK: &str = "https://accounts.stripe.com/r/acct_1#alu_test_1";

pub struct World {
    pub accounts: HashMap<String, String>,
    pub transfers: &'static str,
    pub payouts: &'static str,
    pub requirements: Value,
    pub closed: bool,
    pub interval: &'static str,
    pub interval_can_change: bool,
    pub reads_fail: bool,
    pub lose_next_creation: bool,
    pub refuse_next_key: bool,
}

impl World {
    pub fn finish_sign_up(&mut self) {
        self.transfers = "active";
        self.payouts = "active";
        self.requirements = json!([]);
    }
}

fn refusal(status: u16, code: &str) -> Answer {
    reply(
        status,
        json!({ "error": { "code": code, "message": "refused" } }).to_string(),
    )
}

fn settings(world: &World) -> Answer {
    reply(
        200,
        json!({ "payments": { "payouts": { "schedule": { "interval": world.interval } } } })
            .to_string(),
    )
}

fn create(world: &mut World, request: &Received) -> Answer {
    if std::mem::take(&mut world.refuse_next_key) {
        return refusal(409, "idempotency_error");
    }
    let id = world
        .accounts
        .entry(request.header("idempotency-key").to_owned())
        .or_insert_with(|| format!("acct_{}", Uuid::new_v4().simple()))
        .clone();
    if std::mem::take(&mut world.lose_next_creation) {
        return Answer::Drop;
    }
    reply(200, json!({ "id": id }).to_string())
}

fn read(world: &World, account_id: &str) -> Answer {
    if world.reads_fail {
        return refusal(500, "api_error");
    }
    reply(
        200,
        json!({
            "id": account_id,
            "closed": world.closed,
            "configuration": { "recipient": { "capabilities": { "stripe_balance": {
                "stripe_transfers": { "status": world.transfers },
                "payouts": { "status": world.payouts }
            } } } },
            "requirements": { "entries": world.requirements }
        })
        .to_string(),
    )
}

fn respond(world: &mut World, request: &Received) -> Answer {
    let path = request.target.split('?').next().unwrap_or_default();
    match (request.method.as_str(), path) {
        ("POST", "/v2/core/accounts") => create(world, request),
        ("POST", "/v2/core/account_links") => reply(200, json!({ "url": LINK }).to_string()),
        ("GET", "/v1/balance_settings") => settings(world),
        ("POST", "/v1/balance_settings") if world.interval_can_change => {
            world.interval = "manual";
            settings(world)
        }
        ("POST", "/v1/balance_settings") => refusal(400, "not_yet"),
        ("GET", path) => match path.strip_prefix("/v2/core/accounts/") {
            Some(account_id) => read(world, account_id),
            None => refusal(404, "not_found"),
        },
        _ => refusal(404, "not_found"),
    }
}

pub struct SameEmail(pub Option<&'static str>);

#[async_trait]
impl HostEmails for SameEmail {
    async fn verified_email(&self, _: Uuid) -> anyhow::Result<Option<String>> {
        Ok(self.0.map(str::to_owned))
    }
}

pub fn guest_payments_for(hosts: &[Uuid]) -> GuestPayments {
    let hosts: Vec<String> = hosts.iter().map(Uuid::to_string).collect();
    GuestPayments::from_lookup(
        |name| match name {
            "GUEST_PAYMENTS_ENABLED" => "true".to_owned(),
            "GUEST_PAYMENTS_HOSTS" => hosts.join(","),
            "APP_WEB_URL" => WEB_URL.to_owned(),
            _ => String::new(),
        },
        "sk_test_fake",
    )
}

pub fn client_of(stripe: &FakeStripe) -> Client {
    let mut client = Client::new("sk_test_fake".to_owned());
    client.set_base_url(&stripe.url);
    client.set_max_network_retries(0);
    client
}

pub struct Setup {
    pub pool: PgPool,
    pub admin: PgPool,
    pub stripe: FakeStripe,
    pub store: PostgresStore,
    pub host_id: Uuid,
    world: Arc<Mutex<World>>,
}

impl Setup {
    pub async fn start() -> Option<Self> {
        let pool = testing::pool().await?;
        let admin = testing::superuser_pool().await?;
        let host_id = testing::signed_up_account(&pool).await;
        let world = Arc::new(Mutex::new(World {
            accounts: HashMap::new(),
            transfers: "restricted",
            payouts: "restricted",
            requirements: json!([{
                "awaiting_action_from": "user",
                "minimum_deadline": { "status": "currently_due" }
            }]),
            closed: false,
            interval: "daily",
            interval_can_change: true,
            reads_fail: false,
            lose_next_creation: false,
            refuse_next_key: false,
        }));
        let shared = world.clone();
        let stripe =
            FakeStripe::start(move |request, _| respond(&mut shared.lock().unwrap(), request))
                .await;
        Some(Self {
            store: PostgresStore::new(pool.clone()),
            pool,
            admin,
            stripe,
            host_id,
            world,
        })
    }

    pub fn world(&self) -> MutexGuard<'_, World> {
        self.world.lock().unwrap()
    }

    pub fn service(&self) -> Service {
        self.service_with(
            guest_payments_for(&[self.host_id]),
            Some("host@example.com"),
        )
    }

    pub fn service_with(&self, on: GuestPayments, email: Option<&'static str>) -> Service {
        Service::new(
            self.store.clone(),
            StripeGateway::new(&client_of(&self.stripe)),
            Arc::new(SameEmail(email)),
            on,
            WEB_URL,
        )
    }

    pub fn receiver(&self) -> EventReceiver {
        EventReceiver::new(
            self.store.clone(),
            vec![(Feed::Accounts, ACCOUNTS_SECRET.to_owned())],
            false,
        )
        .with_handler(Arc::new(self.service()))
    }

    pub fn calls(&self, method: &str, path: &str) -> Vec<Received> {
        self.stripe
            .received()
            .into_iter()
            .filter(|request| {
                request.method == method && request.target.split('?').next() == Some(path)
            })
            .collect()
    }

    pub async fn account_id(&self) -> String {
        self.store
            .account(self.host_id)
            .await
            .unwrap()
            .expect("a Stripe account")
            .account_id
    }

    pub async fn row(&self) -> Value {
        sqlx::query_scalar(
            "SELECT to_jsonb(a) FROM app.host_stripe_accounts a WHERE a.host_id = $1",
        )
        .bind(self.host_id)
        .fetch_one(&self.admin)
        .await
        .unwrap()
    }

    pub async fn make_last_check_old(&self) {
        sqlx::query(
            "UPDATE app.host_stripe_accounts SET checked_at = now() - interval '11 minutes' WHERE host_id = $1",
        )
        .bind(self.host_id)
        .execute(&self.admin)
        .await
        .unwrap();
    }
}

pub fn account_event(event_id: &str, account_id: &str) -> String {
    json!({
        "id": event_id,
        "object": "v2.core.event",
        "type": "v2.core.account[requirements].updated",
        "livemode": false,
        "context": null,
        "related_object": {
            "id": account_id,
            "type": "v2.core.account",
            "url": format!("/v2/core/accounts/{account_id}")
        }
    })
    .to_string()
}

pub async fn deliver(receiver: &EventReceiver, body: &str) -> Result<(), Refusal> {
    let now = Utc::now();
    receiver
        .receive(&sign(ACCOUNTS_SECRET, now, body), body.as_bytes(), now)
        .await
}
