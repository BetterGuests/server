use std::sync::Arc;
use std::time::Duration;

use sqlx::PgPool;
use uuid::Uuid;

use super::super::*;
use super::fake_stripe::*;
use super::fakes::FakeGateway;
use crate::listings::{
    Address, Amenity, CreateListingInput, ListingService, ListingType, PostgresListingStore,
    PropertyType,
};
use crate::testing;

pub struct Database {
    pub pool: PgPool,
    pub admin: PgPool,
    pub store: PostgresStore,
}

pub async fn database() -> Option<Database> {
    let pool = testing::pool().await?;
    let admin = testing::superuser_pool().await?;
    let store = PostgresStore::new(pool.clone());
    Some(Database { pool, admin, store })
}

impl Database {
    pub async fn booking_for(&self, host_id: Uuid) -> Uuid {
        let guest_id = testing::signed_up_account(&self.pool).await;
        let street = testing::unique_street_code();
        let listing = ListingService::new(Arc::new(PostgresListingStore::new(self.pool.clone())))
            .create_listing(
                host_id,
                CreateListingInput {
                    title: format!("Fee claims {street}"),
                    description: "A listing used by the host fee integration test.".to_owned(),
                    address: Address {
                        line1: format!("Fee Way {street}"),
                        city: "Feeville".to_owned(),
                        region: "Tennessee".to_owned(),
                        country_code: "US".to_owned(),
                        latitude: 35.9,
                        longitude: -83.6,
                        ..Address::default()
                    },
                    listing_type: ListingType::ENTIRE_PLACE,
                    property_type: PropertyType::CABIN,
                    max_guests: 4,
                    minimum_age_to_book: 21,
                    bedrooms: 1,
                    beds: 1,
                    bathrooms: 1.0,
                    amenities: vec![Amenity::WIFI],
                    ..CreateListingInput::default()
                },
            )
            .await
            .expect("create listing");
        let booking_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO app.bookings (id, listing_id, guest_id, status, starts_on, ends_on)
             VALUES ($1, $2, $3, 'confirmed', CURRENT_DATE + 30, CURRENT_DATE + 32)",
        )
        .bind(booking_id)
        .bind(listing.id)
        .bind(guest_id)
        .execute(&self.admin)
        .await
        .expect("insert booking");
        booking_id
    }

    async fn host_with_card(&self) -> Uuid {
        let host_id = testing::signed_up_account(&self.pool).await;
        self.store
            .save_customer(host_id, "cus_1")
            .await
            .expect("customer");
        let setup = CardSetup {
            customer_id: "cus_1".to_owned(),
            payment_method_id: "pm_1".to_owned(),
            ..CardSetup::default()
        };
        self.store
            .save_card(host_id, &setup, true)
            .await
            .expect("card");
        host_id
    }

    async fn expire_claim(&self, booking_id: Uuid) {
        sqlx::query(
            "UPDATE app.host_fee_charges SET claimed_at = now() - interval '6 minutes' WHERE booking_id = $1",
        )
        .bind(booking_id)
        .execute(&self.admin)
        .await
        .expect("expire claim");
    }

    async fn claim_at_once(&self, charge: &Charge) -> usize {
        let workers: Vec<_> = (0..8)
            .map(|_| {
                let store = self.store.clone();
                let charge = charge.clone();
                tokio::spawn(async move { store.claim_charge(&charge).await.expect("claim") })
            })
            .collect();
        let mut won = 0;
        for worker in workers {
            if worker.await.expect("worker") {
                won += 1;
            }
        }
        won
    }

    async fn refund_due(&self, booking_id: Uuid) -> bool {
        self.store
            .due_refunds(1000, Duration::ZERO)
            .await
            .expect("due refunds")
            .iter()
            .any(|item| item.booking_id == booking_id)
    }

    async fn stored(&self, host_id: Uuid, booking_id: Uuid) -> Charge {
        self.store
            .charge(host_id, booking_id)
            .await
            .expect("select")
            .expect("a charge")
    }
}

fn first_attempt(host_id: Uuid, booking_id: Uuid) -> Charge {
    Charge {
        booking_id,
        host_id,
        base_cents: 40000,
        amount_cents: 4030,
        currency: "usd".to_owned(),
        attempts: 1,
        ..Charge::default()
    }
}

#[tokio::test]
async fn only_one_worker_can_charge_a_booking() {
    let Some(database) = database().await else {
        return;
    };
    let store = &database.store;
    let host_id = testing::signed_up_account(&database.pool).await;
    let booking_id = database.booking_for(host_id).await;
    let first = first_attempt(host_id, booking_id);

    assert_eq!(database.claim_at_once(&first).await, 1);
    assert!(!store.on_hold(host_id).await.unwrap());
    let second = Charge {
        attempts: 2,
        ..first.clone()
    };
    assert_eq!(database.claim_at_once(&second).await, 0);
    database.expire_claim(booking_id).await;
    assert!(store.on_hold(host_id).await.unwrap());
    assert!(
        store
            .failed_charges(50, Duration::ZERO, Some(host_id))
            .await
            .unwrap()
            .contains(&FailedCharge {
                booking_id,
                host_id
            })
    );
    assert_eq!(database.claim_at_once(&second).await, 1);
    let stored = database.stored(host_id, booking_id).await;
    assert!(stored.claimed && stored.attempts == 2 && stored.created_at.is_some());
    assert!(store.mark_reversed(&stored).await.unwrap());
    let late = Charge {
        status: STATUS_CHARGED.to_owned(),
        payment_intent_id: "pi_late".to_owned(),
        ..second.clone()
    };
    assert!(!store.settle_charge(&late).await.unwrap());

    assert!(database.refund_due(booking_id).await);
    store.finish_refund(&stored).await.unwrap();
    assert!(!database.refund_due(booking_id).await);

    let cancelled = first_attempt(host_id, database.booking_for(host_id).await);
    sqlx::query("UPDATE app.bookings SET status = 'cancelled' WHERE id = $1")
        .bind(cancelled.booking_id)
        .execute(&database.admin)
        .await
        .unwrap();
    assert_eq!(database.claim_at_once(&cancelled).await, 0);
}

#[tokio::test]
async fn store_saves_customer_once_and_card_details() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let host_id = testing::signed_up_account(&pool).await;
    let store = PostgresStore::new(pool);
    assert!(store.account(host_id).await.unwrap().is_none());
    store.save_customer(host_id, "cus_test").await.unwrap();
    let again = store.save_customer(host_id, "cus_other").await.unwrap();
    assert_eq!(again.stripe_customer_id, "cus_test");
    let card = CardSetup {
        customer_id: "cus_test".to_owned(),
        payment_method_id: "pm_1".to_owned(),
        fingerprint: "print_1".to_owned(),
        card: Card {
            brand: "visa".to_owned(),
            last4: "4242".to_owned(),
            exp_month: 4,
            exp_year: 2031,
        },
    };
    store.save_card(host_id, &card, true).await.unwrap();
    let account = store.account(host_id).await.unwrap().unwrap();
    assert_eq!(account.payment_method_id, "pm_1");
    assert_eq!(account.card, card.card);
    assert!(!store.on_hold(host_id).await.unwrap());
}

#[tokio::test]
async fn concurrent_charges_of_one_booking_move_money_once() {
    let Some(database) = database().await else {
        return;
    };
    let host_id = database.host_with_card().await;
    let booking_id = database.booking_for(host_id).await;
    let gateway = Arc::new(FakeGateway::default());
    let service = Service::new(Arc::new(database.store.clone()), gateway.clone());
    let workers: Vec<_> = (0..8)
        .map(|_| {
            let service = service.clone();
            tokio::spawn(async move { service.charge(host_id, booking_id, 40000, "usd").await })
        })
        .collect();
    for worker in workers {
        worker.await.unwrap().unwrap();
    }
    assert_eq!(gateway.state().charges.len(), 1);
    assert_eq!(
        database.stored(host_id, booking_id).await.status,
        STATUS_CHARGED
    );
}

#[tokio::test]
async fn a_refused_card_is_tried_less_and_less_until_the_host_acts() {
    let Some(database) = database().await else {
        return;
    };
    let host_id = database.host_with_card().await;
    let booking_id = database.booking_for(host_id).await;
    let charge = first_attempt(host_id, booking_id);
    assert!(database.store.claim_charge(&charge).await.unwrap());
    let is_due = async |only_host| {
        database
            .store
            .failed_charges(1000, Duration::from_secs(60 * 60), only_host)
            .await
            .unwrap()
            .iter()
            .any(|item| item.booking_id == booking_id)
    };
    for (attempts, hours_ago, unknown_outcome, due) in [
        (1, 0, false, false),
        (1, 2, false, true),
        (2, 23, false, false),
        (2, 25, false, true),
        (7, 143, false, false),
        (7, 145, false, true),
        (8, 24 * 365, false, false),
        (8, 2, true, true),
    ] {
        sqlx::query(
            "UPDATE app.host_fee_charges
             SET attempts = $2, updated_at = now() - make_interval(hours => $3),
                 claimed_at = CASE WHEN $4 THEN now() - make_interval(hours => $3) END
             WHERE booking_id = $1",
        )
        .bind(booking_id)
        .bind(attempts)
        .bind(hours_ago)
        .bind(unknown_outcome)
        .execute(&database.admin)
        .await
        .unwrap();
        assert_eq!(
            is_due(None).await,
            due,
            "{attempts} attempts, {hours_ago} hours ago"
        );
        assert_eq!(is_due(Some(host_id)).await, hours_ago > 0);
    }
}

#[tokio::test]
async fn a_lost_reply_is_checked_with_stripe_before_any_new_charge() {
    let Some(database) = database().await else {
        return;
    };
    let host_id = database.host_with_card().await;
    let booking_id = database.booking_for(host_id).await;
    let stripe = FakeStripe::start(move |request, _| match request.method.as_str() {
        "GET" => reply(
            200,
            format!(
                r#"{{"has_more":false,"data":[{{"id":"pi_taken","status":"succeeded","metadata":{{"booking_id":"{booking_id}"}}}}]}}"#
            ),
        ),
        _ if request.target == "/v1/refunds" => reply(200, r#"{"id":"re_1"}"#),
        _ => Answer::Drop,
    })
    .await;
    let service = Service::new(
        Arc::new(database.store.clone()),
        Arc::new(stripe.gateway().with_max_network_retries(0)),
    );

    service
        .charge(host_id, booking_id, 40000, "usd")
        .await
        .unwrap();
    let stored = database.stored(host_id, booking_id).await;
    assert!(stored.claimed && stored.status == STATUS_FAILED && stored.attempts == 1);
    assert!(!service.on_hold(host_id).await.unwrap());

    service.retry_host(host_id, PayWith::ListingCard).await;
    assert_eq!(stripe.received().len(), 1);

    database.expire_claim(booking_id).await;
    service.retry_host(host_id, PayWith::ListingCard).await;
    let stored = database.stored(host_id, booking_id).await;
    assert_eq!(stored.status, STATUS_CHARGED);
    assert_eq!(stored.payment_intent_id, "pi_taken");
    assert_eq!(stored.attempts, 2);

    service.reverse(host_id, booking_id).await.unwrap();
    assert!(!database.refund_due(booking_id).await);
    let received = stripe.received();
    let methods: Vec<&str> = received
        .iter()
        .map(|request| request.method.as_str())
        .collect();
    assert_eq!(methods, ["POST", "GET", "POST"]);
    assert_eq!(
        received[0].header("idempotency-key"),
        format!("host-fee-{booking_id}-1")
    );
    assert_eq!(
        received[2].header("idempotency-key"),
        format!("host-fee-refund-{booking_id}")
    );
    assert_eq!(received[2].body, "payment_intent=pi_taken");
}
