mod hospitable;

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
    PostgresConnectionStore, ProviderName,
};
use crate::third_party_integrations::repull::Link;
use crate::third_party_integrations::repull::fake_repull::{
    FakePlace, FakeRepull, FakeReservation, KEY,
};
use hospitable::{FakeHospitable, PROPERTY};

const TOTAL_DOLLARS: f64 = 880.50;
const TOTAL_CENTS: i64 = 88_050;
const CLEANING_DOLLARS: f64 = 150.0;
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

fn unused_id() -> i64 {
    i64::from(Uuid::new_v4().as_fields().0) + 1
}

fn day(days_ahead: u64) -> NaiveDate {
    Utc::now().date_naive() + Days::new(days_ahead)
}

fn cleaning(dollars: f64) -> Value {
    json!([{ "name": "Cleaning Fee", "type": "cleaning", "amount": dollars }])
}

struct Site {
    pool: PgPool,
    admin: PgPool,
    host: Uuid,
    guest: Uuid,
    listing: Uuid,
    place_id: i64,
    fake: FakeRepull,
    hospitable: FakeHospitable,
    gateway: Arc<FakeGateway>,
    service: Service,
}

impl Site {
    async fn start() -> Option<Self> {
        Self::open(true).await
    }

    async fn on_hospitable() -> Option<Self> {
        let site = Self::open(false).await?;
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

    async fn open(repull_on: bool) -> Option<Self> {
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

        let hospitable = FakeHospitable::start().await;
        let gateway = Arc::new(FakeGateway::default());
        let fees = host_billing::Service::new(
            Arc::new(host_billing::PostgresStore::new(pool.clone())),
            gateway.clone(),
        );
        let service = Service::new(
            Arc::new(PostgresStore::new(pool.clone())),
            Readers {
                repull: repull_on.then(|| Arc::new(link)),
                hospitable: HospitableBookings::new(
                    Arc::new(HospitableSource::new("", "").with_base_url(&hospitable.url)),
                    hospitable.tokens.clone(),
                    Arc::new(PostgresConnectionStore::new(pool.clone())),
                ),
            },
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
            .record_visit(self.guest, &stay, quoted_cleaning)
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
        world
            .reservation_fees
            .insert(id, cleaning(CLEANING_DOLLARS));
        world.reservation_details.insert(
            id,
            json!({ "bookedAt": Utc::now(), "pmsReservationId": format!("HOST-{id}") }),
        );
        id
    }

    fn details(&self, reservation_id: i64, details: Value) {
        self.fake
            .world()
            .reservation_details
            .insert(reservation_id, details);
    }

    fn cancelled_at_the_host(&self, reservation_id: i64) {
        if let Some(reservation) = self.fake.world().reservations.get_mut(&reservation_id) {
            reservation.status = "cancelled";
        }
    }

    fn same_name(&self) -> Value {
        json!({ "firstName": "maria", "lastName": "STONE", "email": "other@example.com" })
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
    let code = format!("DIR-{id}");
    assert_eq!(booking.confirmation_code.as_deref(), Some(code.as_str()));
    let theirs = format!("HOST-{id}");
    assert_eq!(booking.pms_reservation_id.as_deref(), Some(theirs.as_str()));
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
    site.details(
        earlier,
        json!({ "bookedAt": Utc::now() - TimeDelta::hours(1) }),
    );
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

    site.cancelled_at_the_host(id);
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
    site.cancelled_at_the_host(id);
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
    site.cancelled_at_the_host(id);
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
    site.details(id, json!({}));
    site.look_a_day_later().await;
    assert_eq!(site.status().await, "asked");
    assert!(site.gateway.state().amounts.is_empty());
}

#[tokio::test]
async fn a_first_seen_time_counts_only_when_the_place_was_already_linked() {
    for (linked_first, expected) in [(true, "booked"), (false, "asked")] {
        let Some(site) = Site::start().await else {
            return;
        };
        site.guest_opens_the_page(30, 33).await;
        if !linked_first {
            site.change(
                "UPDATE app.repull_places SET linked_at = now() + interval '1 minute' WHERE listing_id = $1",
            )
            .await;
        }
        let id = site.reserved_at_the_host(30, 33, "direct", site.our_guest());
        site.details(id, json!({ "createdAt": Utc::now() }));
        site.look_a_day_later().await;
        assert_eq!(site.status().await, expected);
    }
}

#[tokio::test]
async fn a_message_from_the_host_system_brings_the_look_forward() {
    let Some(site) = Site::start().await else {
        return;
    };
    let store = &site.service.readers.repull.as_ref().unwrap().store;
    site.guest_opens_the_page(30, 33).await;
    let id = site.reserved_at_the_host(32, 35, "direct", site.our_guest());
    site.look_now().await;
    assert_eq!(site.status().await, "opened");
    store
        .ask_site_looks(site.place_id, Some(id), Some(day(60)))
        .await
        .unwrap();
    site.look_now().await;
    assert_eq!(site.status().await, "opened");
    store
        .ask_site_looks(site.place_id, Some(id), Some(day(32)))
        .await
        .unwrap();
    site.look_now().await;
    assert_eq!(site.gateway.state().amounts, [FEE_CENTS]);

    site.cancelled_at_the_host(id);
    site.look_now().await;
    assert_eq!(site.status().await, "booked");
    store
        .ask_site_looks(site.place_id, Some(id), Some(day(32)))
        .await
        .unwrap();
    site.look_now().await;
    assert_eq!(site.status().await, "cancelled");
    assert_eq!(site.gateway.state().refunded.len(), 1);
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
    site.fake.world().reservation_dollars.insert(id, 1_076.10);
    site.look_a_day_later().await;
    assert_eq!(site.gateway.state().amounts, [9_261]);
}

#[tokio::test]
async fn the_quoted_cleaning_fee_is_used_when_the_host_system_names_none() {
    let service_only = json!([{ "name": "Pet fee", "type": "pet", "amount": 20 }]);
    for (quoted, listed, expected) in [
        (Some(CLEANING_CENTS), None, Some(FEE_CENTS)),
        (
            Some(10_000),
            Some(cleaning(CLEANING_DOLLARS)),
            Some(FEE_CENTS),
        ),
        (Some(0), None, Some(8_805)),
        (
            Some(CLEANING_CENTS),
            Some(service_only.clone()),
            Some(FEE_CENTS),
        ),
        (None, Some(service_only), Some(8_805)),
        (None, Some(cleaning(0.0)), Some(8_805)),
        (None, Some(json!([])), None),
        (None, Some(cleaning(900.0)), None),
        (None, None, None),
    ] {
        let Some(site) = Site::start().await else {
            return;
        };
        site.guest_opens_a_page_quoting(30, 33, quoted).await;
        site.guest_opens_the_page(30, 33).await;
        let id = site.reserved_at_the_host(30, 33, "direct", site.our_guest());
        site.fake.world().reservation_fees.remove(&id);
        if let Some(listed) = &listed {
            site.fake
                .world()
                .reservation_fees
                .insert(id, listed.clone());
        }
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
    site.fake.world().reservation_fees.remove(&reservation);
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
        assert_eq!(matched_by(&maria, &theirs), expected);
    }
    assert_eq!(matched_by(&details("", "", ""), &details("", "", "")), None);
}
