use std::sync::Arc;

use chrono::{Days, NaiveDate, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use super::super::*;
use crate::auth::BanChecker;
use crate::bookings::{
    self, BookingService, CreateBookingInput, DetailStore, PostgresBookingStore, Status,
};
use crate::cancellations::{
    self, CancellationService, Decision, PostgresCancellationStore, ReportStatus, TeamReport,
};
use crate::listings::{
    Address, Amenity, CreateListingInput, ListingService, ListingType, PostgresListingStore,
    PropertyType,
};
use crate::{db, testing};

struct Silent;

impl Disconnector for Silent {
    fn disconnect(&self, _: Uuid) {}
}

impl cancellations::Publisher for Silent {
    fn publish(&self, _: Uuid, _: &str, _: &cancellations::Event) {}
}

struct World {
    pool: PgPool,
    superuser: PgPool,
    store: PostgresBanStore,
    service: BanService,
    cancellations: CancellationService,
    bookings: BookingService,
    admin: Uuid,
    host: Uuid,
    listing: Uuid,
}

fn day(from_today: u64) -> NaiveDate {
    Utc::now().date_naive() + Days::new(from_today)
}

fn stay(listing_id: Uuid, starts_in: u64) -> CreateBookingInput {
    CreateBookingInput {
        listing_id,
        starts_on: day(starts_in),
        ends_on: day(starts_in + 2),
        expected_total_cents: None,
        can_take_payment: false,
    }
}

impl World {
    async fn new() -> Option<Self> {
        let pool = testing::pool().await?;
        let superuser = testing::superuser_pool().await?;
        let admin = testing::signed_up_account(&pool).await;
        let host = testing::signed_up_account(&pool).await;
        let store = PostgresBanStore::new(pool.clone());
        let listing = ListingService::new(Arc::new(PostgresListingStore::new(pool.clone())))
            .create_listing(
                host,
                CreateListingInput {
                    title: "Ban House".to_owned(),
                    description: "A complete listing used by the ban integration test.".to_owned(),
                    address: Address {
                        line1: format!("1 Ban Way {}", testing::unique_street_code()),
                        city: "Banville".to_owned(),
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
        let world = Self {
            service: BanService::new(
                Arc::new(store.clone()),
                testing::proof_service(pool.clone()),
                Arc::new(Silent),
            ),
            cancellations: CancellationService::new(
                Arc::new(PostgresCancellationStore::new(pool.clone())),
                Arc::new(Silent),
            ),
            bookings: BookingService::new(Arc::new(PostgresBookingStore::new(pool.clone()))),
            pool,
            superuser,
            store,
            admin,
            host,
            listing,
        };
        world.grant_admin(admin).await;
        sqlx::query(
            "UPDATE app.listings SET status = 'published', host_name = 'Hana Host' WHERE id = $1",
        )
        .bind(listing)
        .execute(&world.superuser)
        .await
        .unwrap();
        Some(world)
    }

    async fn account(&self) -> Uuid {
        testing::signed_up_account(&self.pool).await
    }

    async fn grant_admin(&self, account_id: Uuid) {
        sqlx::query("INSERT INTO app.admin_accounts (account_id, email) VALUES ($1, $2)")
            .bind(account_id)
            .bind(format!("{account_id}@example.test"))
            .execute(&self.superuser)
            .await
            .unwrap();
    }

    async fn revoke_admins(&self, accounts: &[Uuid]) {
        sqlx::query("DELETE FROM app.admin_accounts WHERE account_id = ANY($1)")
            .bind(accounts)
            .execute(&self.superuser)
            .await
            .unwrap();
    }

    async fn request(&self, starts_in: u64) -> Result<(Uuid, Uuid), bookings::Error> {
        let guest = self.account().await;
        let booking = self
            .bookings
            .create_booking(guest, stay(self.listing, starts_in))
            .await?;
        Ok((booking.id, guest))
    }

    async fn book(&self, starts_in: u64, status: &str) -> (Uuid, Uuid) {
        let (booking, guest) = self.request(starts_in).await.expect("request booking");
        sqlx::query("UPDATE app.bookings SET status = $2 WHERE id = $1")
            .bind(booking)
            .bind(status)
            .execute(&self.superuser)
            .await
            .unwrap();
        (booking, guest)
    }

    async fn ban(&self, account_id: Uuid) -> Uuid {
        self.service
            .ban(self.admin, ban_request(account_id, "Fraud."))
            .await
            .expect("ban")
    }

    async fn paused_by(&self) -> String {
        sqlx::query_scalar(
            "SELECT COALESCE((SELECT paused_by FROM app.listing_suspensions WHERE listing_id = $1 AND lifted_at IS NULL), '')",
        )
        .bind(self.listing)
        .fetch_one(&self.superuser)
        .await
        .unwrap()
    }

    async fn text(&self, query: &'static str, id: Uuid) -> String {
        sqlx::query_scalar(query)
            .bind(id)
            .fetch_one(&self.superuser)
            .await
            .unwrap()
    }

    async fn administer(&self, statement: &'static str, id: Uuid) {
        sqlx::query(statement)
            .bind(id)
            .execute(&self.superuser)
            .await
            .unwrap();
    }

    async fn team_report(
        &self,
        viewer: Uuid,
        status: ReportStatus,
        booking: Uuid,
    ) -> Option<TeamReport> {
        self.cancellations
            .reports(viewer, status)
            .await
            .expect("list disputes")
            .into_iter()
            .find(|dispute| dispute.report.booking_id == booking)
    }

    async fn is_banned(&self, account_id: Uuid) -> bool {
        self.store.is_banned(account_id).await.unwrap()
    }
}

fn ban_request(account_id: Uuid, reason: &str) -> Request {
    Request {
        account_id,
        reason: reason.to_owned(),
    }
}

#[tokio::test]
async fn banning_a_host_pauses_listings_and_stops_bookings_until_the_ban_is_lifted() {
    let Some(w) = World::new().await else {
        return;
    };
    assert!(!w.is_banned(w.host).await);
    let ban_id = w.ban(w.host).await;

    assert!(w.is_banned(w.host).await);
    assert_eq!(w.paused_by().await, "ban");
    assert!(matches!(
        w.request(30).await,
        Err(bookings::Error::ListingPaused)
    ));
    assert!(matches!(
        w.cancellations.unpause_listing(w.admin, w.listing).await,
        Err(cancellations::Error::HostBanned)
    ));
    sqlx::query("DELETE FROM app.listing_suspensions WHERE listing_id = $1")
        .bind(w.listing)
        .execute(&w.superuser)
        .await
        .unwrap();
    assert!(
        matches!(w.request(34).await, Err(bookings::Error::ListingPaused)),
        "the ban must refuse bookings without a pause row"
    );
    sqlx::query(
        "INSERT INTO app.listing_suspensions (listing_id, host_id, reason, paused_by) VALUES ($1, $2, 'Account suspended', 'ban')",
    )
    .bind(w.listing)
    .bind(w.host)
    .execute(&w.superuser)
    .await
    .unwrap();
    assert!(matches!(
        w.service.ban(w.admin, ban_request(w.host, "again")).await,
        Err(Error::AlreadyBanned)
    ));

    w.service.lift(w.admin, ban_id).await.unwrap();
    assert!(!w.is_banned(w.host).await);
    assert_eq!(w.paused_by().await, "");
    w.request(38).await.expect("booking after lifting");
    assert!(matches!(
        w.service.lift(w.admin, ban_id).await,
        Err(Error::BanNotFound)
    ));
    w.ban(w.host).await;
    w.revoke_admins(&[w.admin]).await;
}

#[tokio::test]
async fn lifting_a_ban_keeps_a_pause_the_team_made_for_another_reason() {
    let Some(w) = World::new().await else {
        return;
    };
    w.cancellations
        .pause_listing(w.admin, w.listing, "Photos under review")
        .await
        .unwrap();
    let ban_id = w.ban(w.host).await;
    w.service.lift(w.admin, ban_id).await.unwrap();
    assert_eq!(w.paused_by().await, "team");
    w.revoke_admins(&[w.admin]).await;
}

#[tokio::test]
async fn a_ban_cancels_nothing_until_the_team_cancels_a_booking() {
    let Some(w) = World::new().await else {
        return;
    };
    let (paid, paid_guest) = w.book(20, "confirmed").await;
    let (held, _) = w.book(30, "requested").await;
    let (underway, _) = w.book(40, "confirmed").await;
    sqlx::query(
        "UPDATE app.bookings SET starts_on = CURRENT_DATE - 1, ends_on = CURRENT_DATE + 2 WHERE id = $1",
    )
    .bind(underway)
    .execute(&w.superuser)
    .await
    .unwrap();
    assert!(matches!(
        w.cancellations.team_cancel(w.admin, paid).await,
        Err(cancellations::Error::BookingNotFound)
    ));

    w.ban(w.host).await;
    let list = w.service.list(w.admin).await.unwrap();
    let ban = list
        .iter()
        .find(|ban| ban.account_id == w.host)
        .expect("listed");
    assert_eq!(ban.name, "Hana Host");
    assert_eq!(ban.lifted_at, None);
    assert_eq!(
        ban.bookings.iter().map(|b| b.id).collect::<Vec<_>>(),
        [underway, paid, held]
    );
    assert!(ban.bookings.iter().all(|booking| booking.banned_is_host));
    let statuses: Vec<String> =
        sqlx::query_scalar("SELECT status FROM app.bookings WHERE id = ANY($1) ORDER BY starts_on")
            .bind(vec![paid, held, underway])
            .fetch_all(&w.superuser)
            .await
            .unwrap();
    assert_eq!(statuses, ["confirmed", "confirmed", "requested"]);

    w.ban(paid_guest).await;
    let list = w.service.list(w.admin).await.unwrap();
    let guest_ban = list
        .iter()
        .find(|ban| ban.account_id == paid_guest)
        .expect("listed guest");
    assert_eq!(guest_ban.name, "Member");
    assert_eq!(guest_ban.bookings.len(), 1);
    assert!(!guest_ban.bookings[0].banned_is_host);

    assert!(matches!(
        w.cancellations.team_cancel(paid_guest, paid).await,
        Err(cancellations::Error::NotAdmin)
    ));
    w.cancellations
        .team_cancel(w.admin, paid)
        .await
        .expect("cancel the paid booking");
    assert_eq!(
        w.text(
            "SELECT cancelled_by FROM app.booking_cancellations WHERE booking_id = $1",
            paid
        )
        .await,
        "team"
    );
    w.cancellations
        .team_cancel(w.admin, held)
        .await
        .expect("cancel the held request");
    for booking in [paid, held] {
        assert_eq!(
            w.text("SELECT status FROM app.bookings WHERE id = $1", booking)
                .await,
            "cancelled"
        );
    }
    assert!(matches!(
        w.cancellations.team_cancel(w.admin, underway).await,
        Err(cancellations::Error::StayUnderway)
    ));
    assert!(matches!(
        w.cancellations.team_cancel(w.admin, paid).await,
        Err(cancellations::Error::BookingNotFound)
    ));
    w.revoke_admins(&[w.admin]).await;
}

#[tokio::test]
async fn the_team_sees_open_and_resolved_disputes_and_a_party_cannot_decide() {
    let Some(w) = World::new().await else {
        return;
    };
    let (booking, guest) = w.book(1, "confirmed").await;
    w.administer(
        "INSERT INTO app.account_names (account_id, display_name) VALUES ($1, 'Gil Guest')
         ON CONFLICT (account_id) DO UPDATE SET display_name = excluded.display_name",
        guest,
    )
    .await;
    w.administer(
        "UPDATE app.listings SET check_in_time = '00:00' WHERE id = $1",
        w.listing,
    )
    .await;
    w.administer(
        "UPDATE app.bookings SET starts_on = (now() AT TIME ZONE 'America/New_York')::date, ends_on = CURRENT_DATE + 3 WHERE id = $1",
        booking,
    )
    .await;
    w.cancellations
        .report(guest, booking, "No hot water.")
        .await
        .expect("report");

    let open = w
        .team_report(w.admin, ReportStatus::Open, booking)
        .await
        .expect("open dispute");
    assert_eq!(open.guest_name, "Gil Guest");
    assert_eq!(open.host_name, "Hana Host");
    assert!(open.can_decide);
    assert_eq!(open.resolved_at, None);
    w.grant_admin(w.host).await;
    let own = w
        .team_report(w.host, ReportStatus::Open, booking)
        .await
        .expect("the host admin sees it");
    assert!(!own.can_decide);
    assert!(matches!(
        w.cancellations
            .resolve(w.host, booking, Decision::default())
            .await,
        Err(cancellations::Error::PartyToReport)
    ));
    let decision = Decision {
        note: "Sorry.".to_owned(),
    };
    w.cancellations
        .resolve(w.admin, booking, decision)
        .await
        .expect("resolve");
    assert!(
        w.team_report(w.admin, ReportStatus::Open, booking)
            .await
            .is_none()
    );
    let closed = w
        .team_report(w.admin, ReportStatus::Resolved, booking)
        .await
        .expect("resolved dispute");
    assert_eq!(closed.report.note, "Sorry.");
    assert!(closed.resolved_at.is_some());
    w.revoke_admins(&[w.admin, w.host]).await;
}

#[tokio::test]
async fn the_database_keeps_a_banned_guest_from_being_approved_or_booking() {
    let Some(w) = World::new().await else {
        return;
    };
    let (booking, guest) = w.book(20, "requested").await;
    w.ban(guest).await;
    let store = PostgresBookingStore::new(w.pool.clone());
    assert!(
        store
            .decide(w.host, booking, Status::Pending, "", Utc::now())
            .await
            .is_err(),
        "a banned guest was approved"
    );
    assert!(
        w.bookings
            .create_booking(guest, stay(w.listing, 60))
            .await
            .is_err(),
        "a banned guest booked"
    );
    w.revoke_admins(&[w.admin]).await;
}

#[tokio::test]
async fn the_database_only_lets_admins_ban_members() {
    let Some(w) = World::new().await else {
        return;
    };
    let member = w.account().await;
    let target = w.account().await;
    let other_admin = w.account().await;
    w.grant_admin(other_admin).await;
    let insert = async |actor: Uuid, subject: Uuid| -> Result<(), sqlx::Error> {
        let mut tx = db::user_tx(&w.pool, actor).await?;
        sqlx::query(
            "INSERT INTO app.account_bans (id, account_id, account_name, reason, banned_by) VALUES ($1, $2, 'x', 'x', $3)",
        )
        .bind(Uuid::new_v4())
        .bind(subject)
        .bind(actor)
        .execute(&mut *tx)
        .await?;
        tx.commit().await
    };
    assert!(
        insert(member, target).await.is_err(),
        "a member banned someone"
    );
    assert!(
        insert(w.admin, other_admin).await.is_err(),
        "an admin was banned"
    );
    assert!(matches!(
        w.service
            .ban(w.admin, ban_request(Uuid::new_v4(), "x"))
            .await,
        Err(Error::AccountNotFound)
    ));
    w.ban(target).await;
    let mut tx = db::user_tx(&w.pool, member).await.unwrap();
    let seen: i64 = sqlx::query_scalar("SELECT count(*) FROM app.account_bans")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(seen, 0, "a member sees bans");
    w.revoke_admins(&[w.admin, other_admin]).await;
}
