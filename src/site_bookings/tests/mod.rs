mod emails;
mod hospitable;
mod relay;

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Days, NaiveDate, TimeDelta, Utc};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::service::{matched_by, was_made_before};
use super::*;
use crate::direct_checkout::{GuestContacts, Listings, PostgresCheckoutStore, Stay};
use crate::host_billing::tests::fakes::FakeGateway;
use crate::listings::{
    Address, CreateListingInput, ListingService, ListingType, PostgresListingStore, PropertyType,
};
use crate::testing;
use crate::third_party_integrations::pms::{
    self, GuestDetails, Guests, HospitableBookings, HospitableSource, HostTokens,
    PostgresConnectionStore, ProviderName, SiteReservation, SiteReservationStatus,
};
use hospitable::{FakeHospitable, PROPERTY};

const TOTAL_CENTS: i64 = 88_050;
const CLEANING_CENTS: i64 = 15_000;
const FEE_CENTS: i64 = 7_305;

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

fn day(days_ahead: u64) -> NaiveDate {
    Utc::now().date_naive() + Days::new(days_ahead)
}

fn fees(label: &str, cents: i64) -> Value {
    json!([{ "label": label, "amount": cents }])
}

struct Site {
    pool: PgPool,
    admin: PgPool,
    host: Uuid,
    guest: Uuid,
    listing: Uuid,
    hospitable: FakeHospitable,
    gateway: Arc<FakeGateway>,
    service: Service,
}

impl Site {
    async fn start() -> Option<Self> {
        let site = Self::open().await?;
        site.link_to_hospitable().await;
        Some(site)
    }

    async fn link_to_hospitable(&self) {
        pms::PropertyLinks::link(
            &PostgresConnectionStore::new(self.pool.clone()),
            self.host,
            &ProviderName::HOSPITABLE,
            &[pms::Link {
                listing_id: self.listing,
                property_id: PROPERTY.to_owned(),
            }],
        )
        .await
        .expect("link the property");
    }

    async fn open() -> Option<Self> {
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

        let hospitable = FakeHospitable::start().await;
        let gateway = Arc::new(FakeGateway::default());
        let fees = host_billing::Service::new(
            Arc::new(host_billing::PostgresStore::new(pool.clone())),
            gateway.clone(),
        );
        let service = Service::new(
            Arc::new(PostgresStore::new(pool.clone())),
            HospitableBookings::new(
                Arc::new(HospitableSource::new("", "").with_base_url(&hospitable.url)),
                hospitable.tokens.clone(),
                Arc::new(PostgresConnectionStore::new(pool.clone())),
            ),
            Arc::new(Contacts),
            Arc::new(fees),
        );
        Some(Self {
            pool,
            admin,
            host,
            guest,
            listing,
            hospitable,
            gateway,
            service,
        })
    }

    async fn guest_opens_the_page(&self, from: u64, to: u64) {
        self.guest_opens_a_page_quoting(from, to, None).await;
    }

    async fn guest_opens_a_page_quoting(&self, from: u64, to: u64, quoted_cleaning: Option<i64>) {
        let stay = Stay {
            listing_id: self.listing,
            starts_on: day(from),
            ends_on: day(to),
            guests: Guests::default(),
        };
        PostgresCheckoutStore::new(self.pool.clone())
            .record_visit(self.guest, &stay, quoted_cleaning, None)
            .await
            .expect("record the visit");
    }

    fn reserved_at_the_host(&self, from: u64, to: u64, source: &str, guest: Value) -> String {
        let id = self.booked_on_hospitable(from, to, guest);
        self.hospitable.change(&id, "/platform", json!(source));
        self.priced(&id, json!(TOTAL_CENTS));
        id
    }

    fn priced(&self, id: &str, cents: Value) {
        self.hospitable
            .change(id, "/financials/guest/total_price/amount", cents);
    }

    fn listed_fees(&self, id: &str, fees: Value) {
        self.hospitable.change(id, "/financials/guest/fees", fees);
        self.hospitable
            .change(id, "/financials/host/guest_fees", json!([]));
    }

    fn cancelled_at_the_host(&self, id: &str) {
        self.hospitable.change(
            id,
            "/reservation_status/current/category",
            json!("cancelled"),
        );
    }

    fn same_name(&self) -> Value {
        json!({ "first_name": "maria", "last_name": "STONE", "email": "other@example.com" })
    }

    async fn the_booking(&self) -> SiteBooking {
        let seen = self.seen_by(self.host).await;
        let [booking] = seen.bookings.as_slice() else {
            panic!("one booking: {seen:?}");
        };
        booking.clone()
    }

    async fn look_now(&self) {
        self.service.sweep().await.expect("look for bookings");
    }

    fn store(&self) -> PostgresStore {
        PostgresStore::new(self.pool.clone())
    }

    async fn admin(&self) -> Uuid {
        let admin = testing::signed_up_account(&self.pool).await;
        sqlx::query("INSERT INTO app.admin_accounts (account_id, email) VALUES ($1, $2)")
            .bind(admin)
            .bind(format!("{admin}@example.com"))
            .execute(&self.admin)
            .await
            .expect("add admin");
        admin
    }

    async fn notices(&self, account: Uuid, kind: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM app.notifications WHERE account_id = $1 AND kind = $2 AND listing_id = $3",
        )
        .bind(account)
        .bind(kind)
        .bind(self.listing)
        .fetch_one(&self.admin)
        .await
        .expect("count notifications")
    }

    fn our_guest(&self) -> Value {
        json!({ "first_name": "M", "last_name": null, "email": format!("{}@EXAMPLE.com", self.guest) })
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

    let id = site.reserved_at_the_host(30, 33, "direct", site.our_guest());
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
    assert_eq!(booking.cleaning_cents, Some(CLEANING_CENTS));
    assert_eq!(booking.fee_cents, Some(FEE_CENTS));
    assert_eq!(booking.fee_status.as_deref(), Some("charged"));
    assert_eq!(booking.matched_by.as_deref(), Some("email"));
    let code = format!("HOST-{}", &id[..8]);
    assert_eq!(booking.confirmation_code.as_deref(), Some(code.as_str()));
    assert!(
        booking
            .reserved_at
            .is_some_and(|made| made >= booking.sent_at)
    );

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
    site.reserved_at_the_host(50, 53, "direct", site.our_guest());
    site.reserved_at_the_host(31, 33, "direct", site.same_name());
    let earlier = site.reserved_at_the_host(30, 33, "direct", site.our_guest());
    site.hospitable.change(
        &earlier,
        "/booking_date",
        json!(Utc::now() - TimeDelta::hours(1)),
    );
    let stranger = json!({ "first_name": "Maria", "last_name": "Lopez", "email": "m@example.com" });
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

    site.cancelled_at_the_host(&id);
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
    site.change(
        "UPDATE app.site_bookings SET stay_starts = current_date - 1 WHERE listing_id = $1",
    )
    .await;
    site.cancelled_at_the_host(&id);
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
    site.priced(&id, Value::Null);
    site.look_a_day_later().await;
    assert_eq!(site.status().await, "booked");
    assert!(site.gateway.state().amounts.is_empty());

    site.priced(&id, json!(TOTAL_CENTS));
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
    assert!(site.gateway.state().amounts.is_empty());

    site.change(
        "UPDATE app.host_fee_charges SET updated_at = now() - interval '61 minutes'
         WHERE booking_id IN (SELECT id FROM app.site_bookings WHERE listing_id = $1)",
    )
    .await;
    host_billing::Service::new(
        Arc::new(host_billing::PostgresStore::new(site.pool.clone())),
        site.gateway.clone(),
    )
    .retry_failed()
    .await
    .unwrap();
    assert_eq!(
        site.the_booking().await.fee_status.as_deref(),
        Some("charged")
    );
}

#[tokio::test]
async fn the_fee_is_taken_from_the_card_chosen_for_the_listing() {
    let Some(site) = Site::start().await else {
        return;
    };
    sqlx::query(
        "WITH card AS (
             INSERT INTO app.host_cards (id, host_id, payment_method_id)
             VALUES (gen_random_uuid(), $1, 'pm_listing') RETURNING id
         )
         INSERT INTO app.listing_cards (listing_id, host_id, card_id) SELECT $2, $1, id FROM card",
    )
    .bind(site.host)
    .bind(site.listing)
    .execute(&site.admin)
    .await
    .expect("choose a card for the listing");
    site.guest_opens_the_page(30, 33).await;
    site.reserved_at_the_host(30, 33, "direct", site.our_guest());
    site.look_a_day_later().await;
    assert_eq!(site.gateway.state().amounts, [FEE_CENTS]);
    assert_eq!(site.gateway.state().charged_cards, ["pm_listing"]);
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

#[tokio::test]
async fn a_guest_who_changed_the_dates_still_counts() {
    let Some(site) = Site::start().await else {
        return;
    };
    site.guest_opens_the_page(30, 33).await;
    site.reserved_at_the_host(35, 39, "direct", site.our_guest());
    site.look_a_day_later().await;
    let booking = site.the_booking().await;
    assert_eq!(booking.status, "booked");
    assert_eq!((booking.starts_on, booking.ends_on), (day(35), day(39)));
    assert_eq!(site.gateway.state().amounts, [FEE_CENTS]);
}

#[tokio::test]
async fn a_same_name_booking_waits_for_the_host_to_say_yes() {
    let Some(site) = Site::start().await else {
        return;
    };
    site.guest_opens_the_page(30, 33).await;
    site.reserved_at_the_host(30, 33, "direct", site.same_name());
    site.look_a_day_later().await;
    site.look_a_day_later().await;
    let asked = site.the_booking().await;
    assert_eq!(
        (asked.status.as_str(), asked.fee_cents),
        ("asked", Some(FEE_CENTS))
    );
    assert_eq!(asked.matched_by.as_deref(), Some("name"));
    assert_eq!(site.notices(site.host, "site_booking_question").await, 1);
    assert!(site.gateway.state().amounts.is_empty());

    let store = site.store();
    let refused = store.answer(site.guest, asked.id, true).await;
    assert!(matches!(refused, Err(Error::NotFound)));
    store.answer(site.host, asked.id, true).await.unwrap();
    site.look_now().await;
    assert_eq!(site.gateway.state().amounts, [FEE_CENTS]);
    let booking = site.the_booking().await;
    assert_eq!(
        (booking.status.as_str(), booking.host_agreed),
        ("booked", true)
    );
    let again = store.answer(site.host, asked.id, false).await;
    assert!(matches!(again, Err(Error::NotFound)));
}

#[tokio::test]
async fn a_price_changed_before_the_fee_is_charged_is_the_one_used() {
    let Some(site) = Site::start().await else {
        return;
    };
    site.guest_opens_the_page(30, 33).await;
    let id = site.reserved_at_the_host(30, 33, "direct", site.same_name());
    site.look_a_day_later().await;
    assert_eq!(site.the_booking().await.fee_cents, Some(FEE_CENTS));

    site.priced(&id, json!(60_000));
    site.listed_fees(&id, fees("Cleaning Fee", 10_000));
    let asked = site.the_booking().await;
    site.store()
        .answer(site.host, asked.id, true)
        .await
        .unwrap();
    site.look_now().await;
    assert_eq!(site.gateway.state().amounts, [5_000]);

    site.priced(&id, json!(90_000));
    site.look_a_day_later().await;
    assert_eq!(site.the_booking().await.fee_cents, Some(5_000));
    assert_eq!(site.gateway.state().amounts, [5_000]);
}

#[tokio::test]
async fn a_cleaning_fee_the_team_added_is_kept_when_the_price_changes() {
    let Some(site) = Site::start().await else {
        return;
    };
    let (store, admin) = (site.store(), site.admin().await);
    site.guest_opens_the_page(30, 33).await;
    let reservation = site.reserved_at_the_host(30, 33, "direct", site.our_guest());
    site.listed_fees(&reservation, json!([]));
    site.look_a_day_later().await;
    let id = site.the_booking().await.id;
    store.set_cleaning(admin, id, 10_000).await.unwrap();

    site.priced(&reservation, json!(60_000));
    site.listed_fees(&reservation, fees("Cleaning Fee", 20_000));
    site.look_now().await;
    assert_eq!(site.gateway.state().amounts, [5_000]);
}

#[tokio::test]
async fn a_host_who_says_no_is_not_charged_or_asked_again() {
    let Some(site) = Site::start().await else {
        return;
    };
    site.guest_opens_the_page(30, 33).await;
    site.reserved_at_the_host(30, 33, "direct", site.same_name());
    site.look_a_day_later().await;
    let asked = site.the_booking().await;
    site.store()
        .answer(site.host, asked.id, false)
        .await
        .unwrap();
    site.guest_opens_the_page(30, 33).await;
    site.look_a_day_later().await;
    assert_eq!(site.status().await, "opened");
    assert_eq!(site.the_booking().await.status, "denied");
    assert!(site.gateway.state().amounts.is_empty());
}

#[tokio::test]
async fn a_question_goes_away_when_the_booking_is_cancelled() {
    let Some(site) = Site::start().await else {
        return;
    };
    site.guest_opens_the_page(30, 33).await;
    let id = site.reserved_at_the_host(30, 33, "direct", site.same_name());
    site.look_a_day_later().await;
    site.cancelled_at_the_host(&id);
    site.look_a_day_later().await;
    assert_eq!(site.status().await, "missed");
    assert!(site.seen_by(site.host).await.bookings.is_empty());
}

#[tokio::test]
async fn a_booking_with_no_known_time_is_asked_about() {
    let Some(site) = Site::start().await else {
        return;
    };
    site.guest_opens_the_page(30, 33).await;
    let id = site.reserved_at_the_host(30, 33, "direct", site.our_guest());
    site.hospitable.change(&id, "/booking_date", Value::Null);
    site.look_a_day_later().await;
    assert_eq!(site.status().await, "asked");
    assert!(site.gateway.state().amounts.is_empty());
}

#[tokio::test]
async fn the_team_settles_a_dispute() {
    for refund in [true, false] {
        let Some(site) = Site::start().await else {
            return;
        };
        site.guest_opens_the_page(30, 33).await;
        site.reserved_at_the_host(30, 33, "direct", site.our_guest());
        site.look_a_day_later().await;
        let id = site.the_booking().await.id;
        let (store, admin) = (site.store(), site.admin().await);
        let not_theirs = store.dispute(site.guest, id, "No").await;
        assert!(matches!(not_theirs, Err(Error::NotFound)));
        store
            .dispute(site.host, id, "They booked last year")
            .await
            .unwrap();
        assert_eq!(site.the_booking().await.dispute, Some("open"));
        assert_eq!(site.notices(admin, "site_booking_disputed").await, 1);

        assert!(matches!(
            store.for_the_team(site.host).await,
            Err(Error::NotFound)
        ));
        let settled_by_host = store.settle_dispute(site.host, id, true).await;
        assert!(matches!(settled_by_host, Err(Error::NotFound)));
        let waiting = store.for_the_team(admin).await.unwrap();
        let dispute = waiting
            .disputes
            .iter()
            .find(|dispute| dispute.id == id)
            .unwrap();
        assert_eq!(dispute.reason, "They booked last year");
        assert_eq!(dispute.fee_cents, Some(FEE_CENTS));

        store.settle_dispute(admin, id, refund).await.unwrap();
        site.look_now().await;
        let booking = site.the_booking().await;
        let (status, outcome, fee) = if refund {
            ("denied", "refunded", "reversed")
        } else {
            ("booked", "kept", "charged")
        };
        assert_eq!(booking.status, status);
        assert_eq!(booking.dispute, Some(outcome));
        assert_eq!(booking.fee_status.as_deref(), Some(fee));
        assert_eq!(site.gateway.state().refunded.len(), usize::from(refund));
        let again = store.dispute(site.host, id, "Again").await;
        assert!(matches!(again, Err(Error::NotFound)));
    }
}

#[tokio::test]
async fn the_fee_leaves_out_the_cleaning_fee() {
    let Some(site) = Site::start().await else {
        return;
    };
    site.guest_opens_the_page(30, 37).await;
    let id = site.reserved_at_the_host(30, 37, "direct", site.our_guest());
    site.priced(&id, json!(107_610));
    site.look_a_day_later().await;
    assert_eq!(site.gateway.state().amounts, [9_261]);
}

#[tokio::test]
async fn the_quoted_cleaning_fee_is_used_when_the_host_system_names_none() {
    let service_only = fees("Pet fee", 2_000);
    for (quoted, listed, expected) in [
        (Some(CLEANING_CENTS), None, Some(FEE_CENTS)),
        (
            Some(10_000),
            Some(fees("Cleaning Fee", CLEANING_CENTS)),
            Some(FEE_CENTS),
        ),
        (Some(0), None, Some(8_805)),
        (
            Some(CLEANING_CENTS),
            Some(service_only.clone()),
            Some(FEE_CENTS),
        ),
        (None, Some(service_only), Some(8_805)),
        (None, Some(fees("Cleaning Fee", 0)), Some(8_805)),
        (None, None, None),
        (None, Some(fees("Cleaning Fee", 90_000)), None),
    ] {
        let Some(site) = Site::start().await else {
            return;
        };
        site.guest_opens_a_page_quoting(30, 33, quoted).await;
        site.guest_opens_the_page(30, 33).await;
        let id = site.reserved_at_the_host(30, 33, "direct", site.our_guest());
        site.listed_fees(&id, listed.clone().unwrap_or(json!([])));
        site.look_a_day_later().await;
        let charged: Vec<i64> = expected.into_iter().collect();
        assert_eq!(
            site.gateway.state().amounts,
            charged,
            "{quoted:?} {listed:?}"
        );
        assert_eq!(site.the_booking().await.fee_cents, expected);
    }
}

#[tokio::test]
async fn the_team_adds_a_cleaning_fee_we_could_not_see() {
    let Some(site) = Site::start().await else {
        return;
    };
    let (store, admin) = (site.store(), site.admin().await);
    site.guest_opens_the_page(30, 33).await;
    let reservation = site.reserved_at_the_host(30, 33, "direct", site.our_guest());
    site.listed_fees(&reservation, json!([]));
    site.look_a_day_later().await;
    site.look_a_day_later().await;
    assert!(site.gateway.state().amounts.is_empty());
    let kind = "site_booking_cleaning_unknown";
    assert_eq!(site.notices(admin, kind).await, 1);
    let id = site.the_booking().await.id;
    let listed = async || {
        let view = store.for_the_team(admin).await.unwrap();
        view.without_cleaning.iter().any(|booking| booking.id == id)
    };
    assert!(listed().await);
    for (account, cents) in [(site.host, 0), (admin, -1), (admin, TOTAL_CENTS)] {
        let refused = store.set_cleaning(account, id, cents).await;
        assert!(matches!(refused, Err(Error::NotFound)), "{cents}");
    }
    store.set_cleaning(admin, id, CLEANING_CENTS).await.unwrap();
    site.look_now().await;
    assert_eq!(site.gateway.state().amounts, [FEE_CENTS]);
    assert!(!listed().await);
    let again = store.set_cleaning(admin, id, 0).await;
    assert!(matches!(again, Err(Error::NotFound)));
}

#[test]
fn bookings_made_before_we_sent_the_guest_are_told_apart() {
    let at = |time: &str| time.parse::<DateTime<Utc>>().unwrap();
    let sent = at("2026-05-10T12:00:00Z");
    for (made, before) in [
        ("2026-05-10T12:00:01Z", false),
        ("2026-05-10T11:57:00Z", false),
        ("2026-05-10T11:30:00Z", true),
        ("2026-05-10T00:00:00Z", false),
        ("2026-05-09T00:00:00Z", true),
    ] {
        assert_eq!(was_made_before(at(made), sent), before, "{made}");
    }
}

#[test]
fn a_guest_is_known_by_email_or_by_full_name() {
    let details = |first: &str, last: &str, email: &str| GuestDetails {
        first_name: first.to_owned(),
        last_name: last.to_owned(),
        email: email.to_owned(),
        phone: String::new(),
    };
    let maria = details("Maria", "Stone", "maria@example.com");
    for (theirs, expected) in [
        (
            details("M", "", " MARIA@example.com "),
            Some(MatchedBy::Email),
        ),
        (
            details("maria", "STONE", "other@example.com"),
            Some(MatchedBy::Name),
        ),
        (details("Maria", "", ""), None),
        (details("Maria", "Lopez", "other@example.com"), None),
        (details("", "", ""), None),
    ] {
        assert_eq!(
            matched_by(&maria, &KnownEmails::default(), &theirs),
            expected
        );
    }
    assert_eq!(
        matched_by(
            &details("", "", ""),
            &KnownEmails {
                sent: vec![String::new()],
                from_before: vec![String::new()]
            },
            &details("", "", "")
        ),
        None
    );
}
