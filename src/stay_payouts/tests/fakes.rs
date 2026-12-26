use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::http::StatusCode;
use serde_json::Value;
use uuid::Uuid;

use super::super::*;
use crate::guest_payments::Held;
use crate::guest_payments::tests::fakes::{FEE_CENTS, STAY_CENTS, Setup};
use crate::guest_payments::tests::host_money::Payout;
use crate::host_payouts::{self, EventReceiver, Feed, HostEmails};
use crate::stripe_api::Client;

pub const HOST_SHARE: i64 = STAY_CENTS - FEE_CENTS;
const CONNECTED_SECRET: &str = "whsec_connected";
const WEB_URL: &str = "https://app.example.com";
const LONG_ENOUGH: &str = "3 days";

struct NoEmails;

#[async_trait]
impl HostEmails for NoEmails {
    async fn verified_email(&self, _: Uuid) -> anyhow::Result<Option<String>> {
        Ok(None)
    }
}

pub struct Payouts {
    pub base: Setup,
}

impl Payouts {
    pub async fn start() -> Option<Self> {
        Some(Self {
            base: Setup::start().await?,
        })
    }

    fn client(&self) -> Client {
        let mut client = Client::new("sk_test_fake".to_owned());
        client.set_base_url(&self.base.stripe.url);
        client.set_max_network_retries(0);
        client
    }

    pub fn accounts(&self) -> Arc<host_payouts::Service> {
        Arc::new(host_payouts::Service::new(
            host_payouts::PostgresStore::new(self.base.pool.clone()),
            host_payouts::StripeGateway::new(&self.client()),
            Arc::new(NoEmails),
            self.base.switch(true),
            WEB_URL,
        ))
    }

    pub fn service_with(&self, on: bool, may_use_stripe: bool) -> Service {
        Service::new(
            PostgresStore::new(self.base.pool.clone()),
            StripeGateway::new(&self.client()),
            self.base.switch(on),
            self.accounts(),
            may_use_stripe,
        )
    }

    pub fn service(&self) -> Service {
        self.service_with(true, true)
    }

    pub fn receiver(&self) -> Arc<EventReceiver> {
        Arc::new(
            EventReceiver::new(
                host_payouts::PostgresStore::new(self.base.pool.clone()),
                vec![(Feed::Connected, CONNECTED_SECRET.to_owned())],
                false,
            )
            .with_handler(Arc::new(self.service())),
        )
    }

    pub async fn deliver(
        &self,
        receiver: &Arc<EventReceiver>,
        event_id: &str,
        kind: &str,
        payout_id: &str,
    ) -> StatusCode {
        self.base
            .deliver_signed(receiver, CONNECTED_SECRET, event_id, kind, payout_id)
            .await
    }

    pub async fn check_in_was(&self, booking_id: Uuid, ago: &'static str, time_zone: &'static str) {
        sqlx::query(
            "UPDATE app.listings l
             SET time_zone = $3, check_in_time = ((now() - $2::text::interval) AT TIME ZONE $3)::time
             FROM app.bookings b WHERE b.id = $1 AND l.id = b.listing_id",
        )
        .bind(booking_id)
        .bind(ago)
        .bind(time_zone)
        .execute(&self.base.admin)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE app.bookings
             SET starts_on = ((now() - $2::text::interval) AT TIME ZONE $3)::date,
                 ends_on = ((now() - $2::text::interval) AT TIME ZONE $3)::date + 2
             WHERE id = $1",
        )
        .bind(booking_id)
        .bind(ago)
        .bind(time_zone)
        .execute(&self.base.admin)
        .await
        .unwrap();
    }

    pub async fn due(&self) -> Uuid {
        let booking_id = self.base.paid(20).await;
        self.check_in_was(booking_id, LONG_ENOUGH, "America/Phoenix")
            .await;
        booking_id
    }

    pub async fn due_and_earlier(&self) -> (Uuid, Uuid) {
        let first = self.due().await;
        let second = self.base.paid(40).await;
        self.base
            .run(
                "UPDATE app.bookings SET starts_on = current_date - 20, ends_on = current_date - 18 WHERE id = $1",
                second,
            )
            .await;
        (first, second)
    }

    pub async fn sent(&self) -> Uuid {
        let booking_id = self.due().await;
        self.service().settle(booking_id).await.unwrap();
        assert_eq!(self.status(booking_id).await, "sent");
        booking_id
    }

    pub async fn row(&self, booking_id: Uuid) -> Value {
        sqlx::query_scalar("SELECT to_jsonb(p) FROM app.stay_payouts p WHERE p.booking_id = $1")
            .bind(booking_id)
            .fetch_one(&self.base.admin)
            .await
            .unwrap()
    }

    pub async fn status(&self, booking_id: Uuid) -> String {
        self.row(booking_id).await["status"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    pub async fn settled_row(&self, booking_id: Uuid) -> Value {
        let mut row = self.row(booking_id).await;
        for changing in ["checked_at", "last_error"] {
            row.as_object_mut().unwrap().remove(changing);
        }
        row
    }

    pub fn payouts(&self) -> Vec<Payout> {
        self.base.world().host.payouts.clone()
    }

    pub fn times_asked_to_pay(&self) -> usize {
        self.base.calls("POST", "/v1/payouts")
    }

    pub fn keys_used(&self) -> Vec<String> {
        self.base
            .stripe
            .received()
            .iter()
            .filter(|request| request.method == "POST" && request.target == "/v1/payouts")
            .map(|request| request.header("idempotency-key").to_owned())
            .collect()
    }

    pub async fn stop_mid_call(&self, booking_id: Uuid) {
        let store = PostgresStore::new(self.base.pool.clone());
        let held = Held {
            booking_id,
            lease: Uuid::new_v4(),
        };
        store.claim(held).await.unwrap();
        store.begin(held, "ba_first").await.unwrap();
        self.base
            .run(
                "UPDATE app.stay_payouts SET leased_until = now() - interval '1 second' WHERE booking_id = $1",
                booking_id,
            )
            .await;
        assert_eq!(self.status(booking_id).await, "sending");
    }

    pub async fn told(&self, kind: &'static str) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT title || '. ' || body FROM app.notifications
             WHERE account_id = $1 AND kind = $2 ORDER BY created_at",
        )
        .bind(self.base.host_id)
        .bind(kind)
        .fetch_all(&self.base.admin)
        .await
        .unwrap()
    }

    pub async fn is_listed_as_due(&self, booking_id: Uuid) -> bool {
        PostgresStore::new(self.base.pool.clone())
            .due(500)
            .await
            .unwrap()
            .contains(&booking_id)
    }

    pub async fn forget_the_last_check(&self, booking_id: Uuid) {
        self.base
            .run(
                "UPDATE app.stay_payouts SET checked_at = checked_at - interval '2 days' WHERE booking_id = $1",
                booking_id,
            )
            .await;
    }

    pub async fn shown(&self, booking_id: Uuid) -> HostSees {
        self.service()
            .payout_of(self.base.host_id, booking_id)
            .await
            .unwrap()
            .expect("the host sees the payout")
            .state
    }

    pub async fn change_during_the_payout(&self, booking_id: Uuid, change: &'static str) {
        let mut landing = self.base.admin.begin().await.unwrap();
        sqlx::query(change)
            .bind(booking_id)
            .execute(&mut *landing)
            .await
            .unwrap_or_else(|error| panic!("{change}: {error}"));
        let service = self.service();
        let paying = tokio::spawn(async move { service.settle(booking_id).await });
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(!paying.is_finished(), "the payout must wait: {change}");
        assert!(self.payouts().is_empty(), "{change}");
        landing.commit().await.unwrap();
        paying.await.unwrap().unwrap();
    }
}
