use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{Days, NaiveDate, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use super::super::*;
use crate::account_deletion::{self, PostgresAccountDeletionStore};
use crate::bans::{self, BanService, PostgresBanStore};
use crate::bookings::{
    self, Booking, BookingService, CreateBookingInput, GuestGate, LinkChecker, PostgresBookingStore,
};
use crate::listings::{
    Address, Amenity, CreateListingInput, ListingService, ListingType, PostgresListingStore,
    PropertyType,
};
use crate::{db, stays, testing};

#[derive(Default)]
struct PhoneBook(Mutex<HashMap<Uuid, String>>);

impl PhoneBook {
    fn set(&self, account: Uuid, number: &str) {
        self.0.lock().unwrap().insert(account, number.to_owned());
    }
}

#[async_trait]
impl PhoneSource for PhoneBook {
    async fn verified_phone(&self, account: Uuid) -> anyhow::Result<String> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .get(&account)
            .cloned()
            .unwrap_or_default())
    }
}

#[derive(Default)]
struct IdChecks(Mutex<HashMap<Uuid, Uuid>>);

#[async_trait]
impl VerificationChecker for IdChecks {
    async fn current_verification_id(&self, account: Uuid) -> anyhow::Result<Option<Uuid>> {
        Ok(self.0.lock().unwrap().get(&account).copied())
    }
}

struct Silent;

impl bans::Disconnector for Silent {
    fn disconnect(&self, _: Uuid) {}
}

struct World {
    pool: PgPool,
    superuser: PgPool,
    phones: Arc<PhoneBook>,
    checks: Arc<IdChecks>,
    service: Arc<Service>,
    bookings: BookingService,
    bans: BanService,
    admin: Uuid,
    host: Uuid,
    listing: Uuid,
}

fn in_chicago(days_out: u64) -> NaiveDate {
    stays::date_in(Utc::now(), "America/Chicago").unwrap() + Days::new(days_out)
}

fn unique_phone() -> String {
    format!("+1556{:07}", Uuid::new_v4().as_u128() % 10_000_000)
}

fn missing<T>(outcome: Result<T, bookings::Error>) -> Vec<String> {
    match outcome {
        Err(bookings::Error::StepsRequired(missing)) => missing,
        Err(other) => panic!("expected missing steps, got {other}"),
        Ok(_) => panic!("expected missing steps, got success"),
    }
}

impl World {
    async fn new() -> Option<Self> {
        let pool = testing::pool().await?;
        let superuser = testing::superuser_pool().await?;
        let admin = testing::signed_up_account(&pool).await;
        let host = testing::signed_up_account(&pool).await;
        sqlx::query("INSERT INTO app.admin_accounts (account_id, email) VALUES ($1, $2)")
            .bind(admin)
            .bind(format!("{admin}@example.test"))
            .execute(&superuser)
            .await
            .unwrap();
        let phones = Arc::new(PhoneBook::default());
        let checks = Arc::new(IdChecks::default());
        let hasher =
            Hasher::new("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f")
                .unwrap();
        let service = Arc::new(Service::new(
            Arc::new(PostgresStore::new(pool.clone())),
            phones.clone(),
            Some(checks.clone()),
            hasher,
        ));
        let listing = ListingService::new(Arc::new(PostgresListingStore::new(pool.clone())))
            .create_listing(
                host,
                CreateListingInput {
                    title: "Trust House".to_owned(),
                    description: "A complete listing used by the trust integration test."
                        .to_owned(),
                    address: Address {
                        line1: format!("1 Trust Way {}", testing::unique_street_code()),
                        city: "Carbondale".to_owned(),
                        country_code: "US".to_owned(),
                        latitude: 37.7,
                        longitude: -89.2,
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
        sqlx::query(
            "UPDATE app.listings SET status = 'published', nightly_price_cents = 20000, cleaning_fee_cents = 0, time_zone = 'America/Chicago' WHERE id = $1",
        )
        .bind(listing)
        .execute(&superuser)
        .await
        .unwrap();
        Some(Self {
            bookings: BookingService::new(Arc::new(PostgresBookingStore::new(pool.clone())))
                .with_gate(service.clone()),
            bans: BanService::new(
                Arc::new(PostgresBanStore::new(pool.clone())),
                testing::proof_service(pool.clone()),
                Arc::new(Silent),
            ),
            pool,
            superuser,
            phones,
            checks,
            service,
            admin,
            host,
            listing,
        })
    }

    async fn close(&self) {
        sqlx::query("DELETE FROM app.admin_accounts WHERE account_id = $1")
            .bind(self.admin)
            .execute(&self.superuser)
            .await
            .unwrap();
    }

    async fn account(&self) -> Uuid {
        testing::signed_up_account(&self.pool).await
    }

    async fn basics(&self, account: Uuid, phone: &str) {
        self.phones.set(account, phone);
        self.service.sync_phone(account).await.expect("sync phone");
        self.service
            .accept_agreement(account, AGREEMENT_VERSION)
            .await
            .expect("accept agreement");
    }

    async fn guest(&self) -> Uuid {
        let account = self.account().await;
        self.basics(account, &unique_phone()).await;
        account
    }

    async fn pass_id_check(&self, account: Uuid) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO app.identity_verifications (id, account_id, persona_inquiry_id, status, review_state, created_at, updated_at)
             VALUES ($1, $2, $3, 'completed', 'cleared', now(), now())",
        )
        .bind(id)
        .bind(account)
        .bind(format!("native_test_{}", &id.to_string()[..8]))
        .execute(&self.superuser)
        .await
        .unwrap();
        self.checks.0.lock().unwrap().insert(account, id);
        id
    }

    async fn book(
        &self,
        guest: Uuid,
        days_out: u64,
        nights: u64,
    ) -> Result<Booking, bookings::Error> {
        let starts_on = in_chicago(days_out);
        self.bookings
            .create_booking(
                guest,
                CreateBookingInput {
                    listing_id: self.listing,
                    starts_on,
                    ends_on: starts_on + Days::new(nights),
                    expected_total_cents: None,
                    can_take_payment: false,
                },
            )
            .await
    }

    async fn ban(&self, account_id: Uuid, reason: &str) {
        self.bans
            .ban(
                self.admin,
                bans::Request {
                    account_id,
                    reason: reason.to_owned(),
                },
            )
            .await
            .expect("ban");
    }

    async fn insert_booking(
        &self,
        guest: Uuid,
        days_out: u64,
        level: &str,
        verification: Option<Uuid>,
    ) -> Result<(), sqlx::Error> {
        let start = Utc::now().date_naive() + Days::new(days_out);
        let mut tx = db::user_tx(&self.pool, guest).await?;
        sqlx::query(
            "INSERT INTO app.bookings (id, listing_id, guest_id, status, starts_on, ends_on, created_at, verification_id, verification_level)
			VALUES ($1, $2, $3, 'requested', $4, $5, now(), $6, $7)",
        )
        .bind(Uuid::new_v4())
        .bind(self.listing)
        .bind(guest)
        .bind(start)
        .bind(start + Days::new(2))
        .bind(verification)
        .bind(level)
        .execute(&mut *tx)
        .await?;
        tx.commit().await
    }

    async fn identifier_count(&self, account: Uuid) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM app.account_identifiers WHERE account_id = $1")
            .bind(account)
            .fetch_one(&self.superuser)
            .await
            .unwrap()
    }

    async fn linked(&self, account: Uuid) -> bool {
        self.service.linked_to_ban(account).await.unwrap()
    }
}

#[tokio::test]
async fn a_new_guest_must_add_a_phone_and_accept_the_agreement_first() {
    let Some(w) = World::new().await else {
        return;
    };
    let guest = w.account().await;
    assert_eq!(missing(w.book(guest, 10, 2).await), ["phone", "agreement"]);
    w.close().await;
}

#[tokio::test]
async fn the_phone_comes_from_clerk_and_only_its_hash_is_kept() {
    let Some(w) = World::new().await else {
        return;
    };
    let guest = w.account().await;
    assert!(matches!(
        w.service.sync_phone(guest).await,
        Err(Error::NoVerifiedPhone)
    ));
    let number = unique_phone();
    w.phones.set(guest, &number);
    assert!(w.service.sync_phone(guest).await.unwrap().phone_verified);
    let stored: Vec<u8> = sqlx::query_scalar(
        "SELECT value_hash FROM app.account_identifiers WHERE account_id = $1 AND kind = 'phone'",
    )
    .bind(guest)
    .fetch_one(&w.superuser)
    .await
    .unwrap();
    assert_eq!(stored.len(), 32);
    assert_ne!(stored, number.as_bytes());
    w.phones.set(guest, &unique_phone());
    w.service.sync_phone(guest).await.unwrap();
    assert_eq!(w.identifier_count(guest).await, 1);
    w.phones.set(guest, "");
    assert!(matches!(
        w.service.sync_phone(guest).await,
        Err(Error::NoVerifiedPhone)
    ));
    assert!(!w.service.status(guest).await.unwrap().phone_verified);
    w.close().await;
}

#[tokio::test]
async fn only_the_agreement_version_the_website_shows_can_be_accepted() {
    let Some(w) = World::new().await else {
        return;
    };
    let guest = w.account().await;
    assert!(matches!(
        w.service
            .accept_agreement(guest, "guest-agreement-old")
            .await,
        Err(Error::AgreementOutdated)
    ));
    w.close().await;
}

#[tokio::test]
async fn a_booking_with_no_trigger_needs_only_the_basics() {
    let Some(w) = World::new().await else {
        return;
    };
    let guest = w.guest().await;
    let booking = w.book(guest, 10, 2).await.unwrap();
    assert_eq!(booking.verification_level, "basic");
    assert_eq!(booking.verification_id, None);
    let level: String =
        sqlx::query_scalar("SELECT verification_level FROM app.bookings WHERE id = $1")
            .bind(booking.id)
            .fetch_one(&w.superuser)
            .await
            .unwrap();
    assert_eq!(level, "basic");
    w.close().await;
}

#[tokio::test]
async fn each_trigger_asks_for_the_id_check_and_a_passed_check_lets_the_booking_through() {
    let Some(w) = World::new().await else {
        return;
    };
    for (name, days_out, nights) in [
        ("first stay arriving tomorrow", 1, 2),
        ("total $1,500 or more", 20, 8),
        ("14 nights or more", 30, 14),
    ] {
        let guest = w.guest().await;
        assert_eq!(
            missing(w.book(guest, days_out, nights).await),
            ["id_check"],
            "{name}"
        );
        let verification = w.pass_id_check(guest).await;
        let booking = w.book(guest, days_out, nights).await.expect(name);
        assert_eq!(booking.verification_level, "id_check", "{name}");
        assert_eq!(booking.verification_id, Some(verification), "{name}");
    }
    w.close().await;
}

#[tokio::test]
async fn only_the_host_can_require_id_for_a_listing() {
    let Some(w) = World::new().await else {
        return;
    };
    let stranger = w.account().await;
    assert!(matches!(
        w.service
            .set_listing_requirement(stranger, w.listing, true)
            .await,
        Err(Error::NotListingHost)
    ));
    assert!(matches!(
        w.service.listing_requirement(stranger, w.listing).await,
        Err(Error::NotListingHost)
    ));
    w.service
        .set_listing_requirement(w.host, w.listing, true)
        .await
        .unwrap();
    assert!(
        w.service
            .listing_requirement(w.host, w.listing)
            .await
            .unwrap()
    );
    let guest = w.guest().await;
    let decision = w
        .service
        .requirements(guest, w.listing, in_chicago(10), in_chicago(12))
        .await
        .unwrap();
    assert!(decision.triggers.contains(&Trigger::HostRequiresId));
    w.service
        .set_listing_requirement(w.host, w.listing, false)
        .await
        .unwrap();
    w.close().await;
}

#[tokio::test]
async fn only_an_admin_can_flag_an_account_never_their_own() {
    let Some(w) = World::new().await else {
        return;
    };
    let guest = w.guest().await;
    assert!(matches!(
        w.service
            .set_team_requirement(w.host, guest, true, "Damage report")
            .await,
        Err(Error::NotAdmin)
    ));
    assert!(matches!(
        w.service
            .set_team_requirement(w.admin, w.admin, true, "Self")
            .await,
        Err(Error::NotAdmin)
    ));
    assert!(matches!(
        w.service
            .set_team_requirement(w.admin, guest, true, "")
            .await,
        Err(Error::ReasonRequired)
    ));
    w.service
        .set_team_requirement(w.admin, guest, true, "Damage report")
        .await
        .unwrap();
    assert_eq!(missing(w.book(guest, 10, 2).await), ["id_check"]);
    w.service
        .set_team_requirement(w.admin, guest, false, "")
        .await
        .unwrap();
    assert!(!w.service.status(guest).await.unwrap().team_requires_id);
    w.close().await;
}

#[tokio::test]
async fn a_phone_on_two_accounts_asks_both_for_the_id_check() {
    let Some(w) = World::new().await else {
        return;
    };
    let (first, second) = (w.account().await, w.account().await);
    let shared = unique_phone();
    w.basics(first, &shared).await;
    w.basics(second, &shared).await;
    for guest in [first, second] {
        assert_eq!(missing(w.book(guest, 10, 2).await), ["id_check"]);
    }
    w.close().await;
}

#[tokio::test]
async fn a_banned_guests_phone_or_card_on_a_new_account_is_refused() {
    let Some(w) = World::new().await else {
        return;
    };
    let banned = w.account().await;
    let phone_twin = w.account().await;
    let card_twin = w.account().await;
    let banned_phone = unique_phone();
    let banned_card = format!("fp_{}", Uuid::new_v4());
    w.basics(banned, &banned_phone).await;
    w.service.record_card(banned, &banned_card).await;
    w.ban(banned, "Party and damage.").await;
    w.basics(phone_twin, &banned_phone).await;
    w.pass_id_check(phone_twin).await;
    assert!(matches!(
        w.book(phone_twin, 10, 2).await,
        Err(bookings::Error::BookingRefused)
    ));
    w.basics(card_twin, &unique_phone()).await;
    w.service.record_card(card_twin, &banned_card).await;
    assert!(w.linked(card_twin).await);
    assert!(matches!(
        w.book(card_twin, 10, 2).await,
        Err(bookings::Error::BookingRefused)
    ));
    w.close().await;
}

#[tokio::test]
async fn one_account_cannot_see_or_write_anothers_identifiers() {
    let Some(w) = World::new().await else {
        return;
    };
    let owner = w.guest().await;
    let snoop = w.account().await;
    let mut tx = db::user_tx(&w.pool, snoop).await.unwrap();
    let visible: i64 =
        sqlx::query_scalar("SELECT count(*) FROM app.account_identifiers WHERE account_id = $1")
            .bind(owner)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    let overlap: i64 = sqlx::query_scalar("SELECT count(*) FROM app.identifier_overlap($1)")
        .bind(owner)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!((visible, overlap), (0, 0));
    let written = sqlx::query(
        "INSERT INTO app.account_identifiers (account_id, kind, value_hash) VALUES ($1, 'phone', $2)",
    )
    .bind(owner)
    .bind(vec![0u8; 32])
    .execute(&mut *tx)
    .await;
    assert!(written.is_err(), "wrote an identifier for another account");
    w.close().await;
}

#[tokio::test]
async fn the_database_refuses_a_progressive_booking_without_the_basics_or_the_id_check() {
    let Some(w) = World::new().await else {
        return;
    };
    let guest = w.account().await;
    assert!(w.insert_booking(guest, 40, "basic", None).await.is_err());
    w.basics(guest, &unique_phone()).await;
    assert!(w.insert_booking(guest, 40, "id_check", None).await.is_err());
    w.close().await;
}

#[tokio::test]
async fn deleting_an_account_forgets_its_hashes_unless_it_is_banned() {
    let Some(w) = World::new().await else {
        return;
    };
    let plain = w.guest().await;
    let banned = w.guest().await;
    w.service
        .record_card(plain, &format!("fp_{}", Uuid::new_v4()))
        .await;
    w.ban(banned, "Damage.").await;
    let deletion = PostgresAccountDeletionStore::new(w.pool.clone());
    for account in [plain, banned] {
        account_deletion::Store::delete_data(&deletion, account, &[])
            .await
            .expect("delete account data");
    }
    assert_eq!(w.identifier_count(plain).await, 0);
    assert_ne!(w.identifier_count(banned).await, 0);
    w.close().await;
}

#[tokio::test]
async fn a_number_clerk_reports_but_we_cannot_use_forgets_the_old_one() {
    let Some(w) = World::new().await else {
        return;
    };
    let guest = w.guest().await;
    w.phones.set(guest, "not-a-number");
    assert!(matches!(
        w.service.sync_phone(guest).await,
        Err(Error::NoVerifiedPhone)
    ));
    assert!(!w.service.status(guest).await.unwrap().phone_verified);
    w.close().await;
}

#[tokio::test]
async fn re_flagging_keeps_the_newest_reason() {
    let Some(w) = World::new().await else {
        return;
    };
    let guest = w.account().await;
    for reason in ["Noise complaint", "Damage claim 123"] {
        w.service
            .set_team_requirement(w.admin, guest, true, reason)
            .await
            .unwrap();
    }
    let reason: String =
        sqlx::query_scalar("SELECT reason FROM app.account_id_requirements WHERE account_id = $1")
            .bind(guest)
            .fetch_one(&w.superuser)
            .await
            .unwrap();
    assert_eq!(reason, "Damage claim 123");
    w.close().await;
}

#[tokio::test]
async fn an_id_check_that_vanished_does_not_let_the_booking_through() {
    let Some(w) = World::new().await else {
        return;
    };
    let guest = w.guest().await;
    w.checks.0.lock().unwrap().insert(guest, Uuid::new_v4());
    let decision = w
        .service
        .requirements(guest, w.listing, in_chicago(1), in_chicago(3))
        .await
        .unwrap();
    assert_eq!(decision.level, Level::IdCheck);
    assert!(w.book(guest, 1, 2).await.is_err());
    w.close().await;
}

#[tokio::test]
async fn the_database_refuses_an_id_check_booking_on_a_check_that_does_not_count() {
    let Some(w) = World::new().await else {
        return;
    };
    for (name, spoil) in [
        (
            "revoked",
            "UPDATE app.identity_verifications SET revoked_at = now() WHERE id = $1",
        ),
        (
            "rejected",
            "UPDATE app.identity_verifications SET review_state = 'rejected' WHERE id = $1",
        ),
        (
            "expired",
            "UPDATE app.identity_verifications SET last_event_at = now() - interval '366 days' WHERE id = $1",
        ),
        (
            "failed",
            "UPDATE app.identity_verifications SET status = 'failed' WHERE id = $1",
        ),
    ] {
        let guest = w.guest().await;
        let verification = w.pass_id_check(guest).await;
        sqlx::query(spoil)
            .bind(verification)
            .execute(&w.superuser)
            .await
            .unwrap();
        let inserted = w
            .insert_booking(guest, 70, "id_check", Some(verification))
            .await;
        assert!(inserted.is_err(), "{name}");
    }
    w.close().await;
}

#[tokio::test]
async fn an_id_check_booking_cannot_borrow_another_accounts_verification() {
    let Some(w) = World::new().await else {
        return;
    };
    let owner = w.account().await;
    let borrower = w.guest().await;
    let verification = w.pass_id_check(owner).await;
    let inserted = w
        .insert_booking(borrower, 50, "id_check", Some(verification))
        .await;
    assert!(inserted.is_err());
    w.close().await;
}

#[tokio::test]
async fn the_total_uses_the_night_by_night_prices() {
    let Some(w) = World::new().await else {
        return;
    };
    let guest = w.guest().await;
    let start = in_chicago(60);
    sqlx::query(
        "INSERT INTO app.listing_night_rates (listing_id, night, price_cents) VALUES ($1, $2, 140000)",
    )
    .bind(w.listing)
    .bind(start)
    .execute(&w.superuser)
    .await
    .unwrap();
    let decision = w
        .service
        .requirements(guest, w.listing, start, start + Days::new(2))
        .await
        .unwrap();
    assert!(decision.triggers.contains(&Trigger::HighTotal));
    w.close().await;
}

#[tokio::test]
async fn an_unknown_listing_is_an_invalid_booking_and_bad_dates_are_not_decided() {
    let Some(w) = World::new().await else {
        return;
    };
    let guest = w.guest().await;
    let admitted = w
        .service
        .admit(guest, Uuid::new_v4(), in_chicago(10), in_chicago(12))
        .await;
    assert!(matches!(admitted, Err(bookings::Error::InvalidBooking(detail)) if detail.is_empty()));
    assert!(matches!(
        w.service
            .requirements(guest, w.listing, in_chicago(10), in_chicago(10))
            .await,
        Err(Error::BadDates)
    ));
    w.close().await;
}

#[tokio::test]
async fn a_person_can_clear_an_innocent_link() {
    let Some(w) = World::new().await else {
        return;
    };
    let banned = w.guest().await;
    let spouse = w.account().await;
    let card = format!("fp_{}", Uuid::new_v4());
    w.service.record_card(banned, &card).await;
    w.ban(banned, "Party.").await;
    w.basics(spouse, &unique_phone()).await;
    w.service.record_card(spouse, &card).await;
    assert!(matches!(
        w.book(spouse, 70, 2).await,
        Err(bookings::Error::BookingRefused)
    ));
    assert!(matches!(
        w.service
            .set_link_clearance(w.host, spouse, true, "Shared card")
            .await,
        Err(Error::NotAdmin)
    ));
    assert!(matches!(
        w.service
            .set_link_clearance(w.admin, spouse, true, "")
            .await,
        Err(Error::ReasonRequired)
    ));
    w.service
        .set_link_clearance(
            w.admin,
            spouse,
            true,
            "Spouse shares the card; reviewed by support",
        )
        .await
        .unwrap();
    assert!(!w.linked(spouse).await);
    w.book(spouse, 70, 2).await.expect("after review");
    assert!(!w.linked(banned).await);
    w.close().await;
}
