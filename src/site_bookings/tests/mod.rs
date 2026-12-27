use std::sync::Arc;

use async_trait::async_trait;
use chrono::{Days, NaiveDate, Utc};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::service::is_same_guest;
use super::*;
use crate::direct_checkout::{GuestContacts, Listings, PostgresCheckoutStore, Stay};
use crate::host_billing::tests::fakes::FakeGateway;
use crate::listings::{
    Address, CreateListingInput, ListingService, ListingType, PostgresListingStore, PropertyType,
};
use crate::testing;
use crate::third_party_integrations::pms::{GuestDetails, Guests};
use crate::third_party_integrations::repull::fake_repull::{
    FakePlace, FakeRepull, FakeReservation, KEY,
};
use crate::third_party_integrations::repull::{Guest, Link};

const TOTAL_DOLLARS: f64 = 880.50;
const TOTAL_CENTS: i64 = 88_050;
const FEE_CENTS: i64 = 8_805;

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

fn unused_id() -> i64 {
    i64::from(Uuid::new_v4().as_fields().0) + 1
}

fn day(days_ahead: u64) -> NaiveDate {
    Utc::now().date_naive() + Days::new(days_ahead)
}

struct Site {
    pool: PgPool,
    admin: PgPool,
    host: Uuid,
    guest: Uuid,
    listing: Uuid,
    place_id: i64,
    fake: FakeRepull,
    gateway: Arc<FakeGateway>,
    service: Service,
}

impl Site {
    async fn start() -> Option<Self> {
        let pool = testing::pool().await?;
        let admin = testing::superuser_pool().await?;
        let host = testing::signed_up_account(&pool).await;
        let guest = testing::signed_up_account(&pool).await;
        let listing = ListingService::new(Arc::new(PostgresListingStore::new(pool.clone())))
            .create_listing(
                host,
                CreateListingInput {
                    title: "Beach Walk".to_owned(),
                    description: "A short walk to the beach, used by the site booking tests."
                        .to_owned(),
                    address: Address {
                        line1: format!("5 Shore Road {}", testing::unique_street_code()),
                        city: "Seaside".to_owned(),
                        country_code: "US".to_owned(),
                        latitude: 45.99,
                        longitude: -123.92,
                        ..Address::default()
                    },
                    listing_type: ListingType::ENTIRE_PLACE,
                    property_type: PropertyType::HOUSE,
                    max_guests: 4,
                    minimum_age_to_book: 18,
                    bedrooms: 2,
                    beds: 2,
                    bathrooms: 1.0,
                    ..CreateListingInput::default()
                },
            )
            .await
            .expect("create listing")
            .id;
        sqlx::query(
            "INSERT INTO app.host_billing_accounts (host_id, stripe_customer_id, payment_method_id)
             VALUES ($1, 'cus_1', 'pm_1')",
        )
        .bind(host)
        .execute(&admin)
        .await
        .expect("save a card");

        let fake = FakeRepull::start().await;
        let place_id = unused_id();
        fake.world().places.insert(
            place_id,
            FakePlace {
                name: "Beach Walk".to_owned(),
                active: true,
                currency: "USD",
                checks_dates: false,
                nights: std::collections::BTreeMap::new(),
            },
        );
        let url = fake.url.clone();
        let link = Link::from_lookup(
            |name| match name {
                "REPULL_ENABLED" => "true".to_owned(),
                "REPULL_API_KEY" => KEY.to_owned(),
                "REPULL_HOSTS" => host.to_string(),
                "REPULL_API_URL" => url.clone(),
                _ => String::new(),
            },
            &pool,
        )
        .expect("Repull settings");
        link.store
            .link_place(host, listing, place_id, true)
            .await
            .expect("link the place");

        let gateway = Arc::new(FakeGateway::default());
        let fees = host_billing::Service::new(
            Arc::new(host_billing::PostgresStore::new(pool.clone())),
            gateway.clone(),
        );
        let service = Service::new(
            Arc::new(PostgresStore::new(pool.clone())),
            Arc::new(link),
            Arc::new(Contacts),
            Arc::new(fees),
        );
        Some(Self {
            pool,
            admin,
            host,
            guest,
            listing,
            place_id,
            fake,
            gateway,
            service,
        })
    }

    async fn guest_opens_the_page(&self, from: u64, to: u64) {
        let stay = Stay {
            listing_id: self.listing,
            starts_on: day(from),
            ends_on: day(to),
            guests: Guests::default(),
        };
        PostgresCheckoutStore::new(self.pool.clone())
            .record_visit(self.guest, &stay)
            .await
            .expect("record the visit");
    }

    fn reserved_at_the_host(&self, from: u64, to: u64, source: &'static str, guest: Value) -> i64 {
        let id = unused_id();
        let mut world = self.fake.world();
        world.reservations.insert(
            id,
            FakeReservation {
                place_id: self.place_id,
                check_in: day(from),
                check_out: day(to),
                status: "confirmed",
                source,
                guest,
            },
        );
        world.reservation_dollars.insert(id, TOTAL_DOLLARS);
        id
    }

    fn our_guest(&self) -> Value {
        json!({ "firstName": "M", "lastName": "S", "email": format!("{}@EXAMPLE.com", self.guest) })
    }

    async fn change(&self, statement: &'static str) {
        sqlx::query(statement)
            .bind(self.listing)
            .execute(&self.admin)
            .await
            .unwrap_or_else(|error| panic!("{statement}: {error}"));
    }

    async fn look_a_day_later(&self) {
        self.change(
            "UPDATE app.site_bookings
             SET opened_at = opened_at - interval '25 hours', checked_at = checked_at - interval '25 hours'
             WHERE listing_id = $1",
        )
        .await;
        self.service.sweep().await.expect("look for bookings");
    }

    async fn status(&self) -> String {
        sqlx::query_scalar(
            "SELECT status FROM app.site_bookings WHERE listing_id = $1 ORDER BY opened_at DESC LIMIT 1",
        )
        .bind(self.listing)
        .fetch_one(&self.admin)
        .await
        .expect("read the site booking")
    }

    async fn seen_by(&self, account: Uuid) -> Overview {
        PostgresStore::new(self.pool.clone())
            .overview(account)
            .await
            .expect("overview")
    }
}

#[tokio::test]
async fn a_booking_on_the_hosts_site_is_found_and_charged_once() {
    let Some(site) = Site::start().await else {
        return;
    };
    site.guest_opens_the_page(30, 33).await;
    site.look_a_day_later().await;
    assert_eq!(site.status().await, "opened");
    assert!(site.gateway.state().amounts.is_empty());

    site.reserved_at_the_host(30, 33, "direct", site.our_guest());
    site.look_a_day_later().await;
    site.look_a_day_later().await;
    assert_eq!(site.gateway.state().amounts, [FEE_CENTS]);

    let seen = site.seen_by(site.host).await;
    assert_eq!(seen.guests_sent, 1);
    let [booking] = seen.bookings.as_slice() else {
        panic!("one booking: {seen:?}");
    };
    assert_eq!(booking.listing_title, "Beach Walk");
    assert_eq!((booking.starts_on, booking.ends_on), (day(30), day(33)));
    assert_eq!(booking.status, "booked");
    assert_eq!(booking.total_cents, Some(TOTAL_CENTS));
    assert_eq!(booking.fee_cents, Some(FEE_CENTS));
    assert_eq!(booking.fee_status.as_deref(), Some("charged"));

    let theirs = site.seen_by(site.guest).await;
    assert_eq!((theirs.guests_sent, theirs.bookings.len()), (0, 0));
}

#[tokio::test]
async fn bookings_that_did_not_come_from_our_guest_are_never_charged() {
    let Some(site) = Site::start().await else {
        return;
    };
    site.guest_opens_the_page(30, 33).await;
    site.reserved_at_the_host(30, 33, "airbnb", site.our_guest());
    site.reserved_at_the_host(31, 33, "direct", site.our_guest());
    let stranger = json!({ "firstName": "Maria", "lastName": "Lopez", "email": "m@example.com" });
    site.reserved_at_the_host(30, 33, "direct", stranger);
    site.look_a_day_later().await;
    assert_eq!(site.status().await, "opened");
    assert!(site.gateway.state().amounts.is_empty());
}

#[tokio::test]
async fn a_booking_cancelled_before_check_in_gives_the_fee_back() {
    let Some(site) = Site::start().await else {
        return;
    };
    site.guest_opens_the_page(30, 33).await;
    let id = site.reserved_at_the_host(30, 33, "direct", site.our_guest());
    site.look_a_day_later().await;
    assert_eq!(site.status().await, "booked");

    if let Some(reservation) = site.fake.world().reservations.get_mut(&id) {
        reservation.status = "cancelled";
    }
    site.look_a_day_later().await;
    assert_eq!(site.status().await, "cancelled");
    assert_eq!(site.gateway.state().refunded.len(), 1);
    let seen = site.seen_by(site.host).await;
    assert_eq!(seen.bookings[0].fee_status.as_deref(), Some("reversed"));

    site.guest_opens_the_page(30, 33).await;
    site.reserved_at_the_host(30, 33, "direct", site.our_guest());
    site.look_a_day_later().await;
    assert_eq!(site.gateway.state().amounts, [FEE_CENTS, FEE_CENTS]);
}

#[tokio::test]
async fn a_booking_cancelled_after_check_in_keeps_the_fee() {
    let Some(site) = Site::start().await else {
        return;
    };
    site.guest_opens_the_page(30, 33).await;
    let id = site.reserved_at_the_host(30, 33, "direct", site.our_guest());
    site.look_a_day_later().await;
    site.change("UPDATE app.site_bookings SET starts_on = current_date - 1 WHERE listing_id = $1")
        .await;
    if let Some(reservation) = site.fake.world().reservations.get_mut(&id) {
        reservation.status = "cancelled";
    }
    site.look_a_day_later().await;
    assert_eq!(site.status().await, "booked");
    assert!(site.gateway.state().refunded.is_empty());
}

#[tokio::test]
async fn a_booking_without_a_price_waits_for_one() {
    let Some(site) = Site::start().await else {
        return;
    };
    site.guest_opens_the_page(30, 33).await;
    let id = site.reserved_at_the_host(30, 33, "direct", site.our_guest());
    site.fake.world().reservation_dollars.clear();
    site.look_a_day_later().await;
    assert_eq!(site.status().await, "booked");
    assert!(site.gateway.state().amounts.is_empty());

    site.fake
        .world()
        .reservation_dollars
        .insert(id, TOTAL_DOLLARS);
    site.look_a_day_later().await;
    assert_eq!(site.gateway.state().amounts, [FEE_CENTS]);
}

#[tokio::test]
async fn a_refused_card_puts_the_host_on_hold() {
    let Some(site) = Site::start().await else {
        return;
    };
    site.gateway.state().charge_error = Some("card declined");
    site.guest_opens_the_page(30, 33).await;
    site.reserved_at_the_host(30, 33, "direct", site.our_guest());
    site.look_a_day_later().await;
    let on_hold: bool = sqlx::query_scalar("SELECT app.host_billing_on_hold($1)")
        .bind(site.host)
        .fetch_one(&site.pool)
        .await
        .unwrap();
    assert!(on_hold);

    site.gateway.state().charge_error = None;
    site.look_a_day_later().await;
    assert_eq!(site.gateway.state().amounts, [FEE_CENTS]);
}

#[tokio::test]
async fn a_visit_that_never_became_a_booking_is_dropped() {
    let Some(site) = Site::start().await else {
        return;
    };
    site.guest_opens_the_page(30, 33).await;
    site.guest_opens_the_page(30, 33).await;
    assert_eq!(site.seen_by(site.host).await.guests_sent, 1);
    site.change(
        "UPDATE app.site_bookings SET opened_at = now() - interval '31 days' WHERE listing_id = $1",
    )
    .await;
    site.look_a_day_later().await;
    assert_eq!(site.status().await, "missed");
}

#[tokio::test]
async fn a_host_fee_still_needs_a_real_booking() {
    let Some(site) = Site::start().await else {
        return;
    };
    let made_up = sqlx::query(
        "INSERT INTO app.host_fee_charges (booking_id, host_id, base_cents, amount_cents, currency, status)
         VALUES (gen_random_uuid(), $1, 100, 10, 'usd', 'failed')",
    )
    .bind(site.host)
    .execute(&site.admin)
    .await;
    let code = crate::db::error_code(&made_up.unwrap_err());
    assert_eq!(code.as_deref(), Some("23503"));
}

#[test]
fn a_guest_is_known_by_email_or_by_full_name() {
    let details = |first: &str, last: &str, email: &str| GuestDetails {
        first_name: first.to_owned(),
        last_name: last.to_owned(),
        email: email.to_owned(),
        phone: String::new(),
    };
    let guest = |first: &str, last: &str, email: &str| Guest {
        first_name: first.to_owned(),
        last_name: last.to_owned(),
        email: email.to_owned(),
        phone: None,
    };
    let maria = details("Maria", "Stone", "maria@example.com");
    for (theirs, expected) in [
        (guest("M", "", " MARIA@example.com "), true),
        (guest("maria", "STONE", "other@example.com"), true),
        (guest("Maria", "", ""), false),
        (guest("Maria", "Lopez", "other@example.com"), false),
        (guest("", "", ""), false),
    ] {
        assert_eq!(is_same_guest(&maria, &theirs), expected);
    }
    assert!(!is_same_guest(&details("", "", ""), &guest("", "", "")));
}
