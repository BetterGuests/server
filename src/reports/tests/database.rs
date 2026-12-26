use std::sync::Arc;

use chrono::{Days, NaiveDate, Utc};
use sqlx::PgPool;
use tokio::sync::{Mutex, MutexGuard};
use uuid::Uuid;

use super::super::*;
use crate::bookings::{BookingService, CreateBookingInput, PostgresBookingStore};
use crate::listings::{
    Address, Amenity, CreateListingInput, ListingService, ListingType, PostgresListingStore,
    PropertyType,
};
use crate::messages::{self, OpenTarget, PostgresMessageStore};
use crate::notifications::{EmailQueue, PostgresNotificationStore, TeamAlert, TeamAlertQueue};
use crate::{db, testing};

static REPORTS: Mutex<()> = Mutex::const_new(());

const MAKE_ADMIN: &str = "INSERT INTO app.admin_accounts (account_id, email) VALUES ($1, $2)";

struct World {
    _exclusive: MutexGuard<'static, ()>,
    pool: PgPool,
    superuser: PgPool,
    service: ReportService,
    host: Uuid,
    guest: Uuid,
    admin: Uuid,
    listing: Uuid,
    booking: Uuid,
    conversation: Uuid,
}

impl World {
    async fn new() -> Option<Self> {
        let pool = testing::pool().await?;
        let superuser = testing::superuser_pool().await?;
        let exclusive = REPORTS.lock().await;
        let host = testing::signed_up_account(&pool).await;
        let guest = testing::signed_up_account(&pool).await;
        let admin = testing::signed_up_account(&pool).await;
        let input = CreateListingInput {
            title: "Report House".to_owned(),
            description: "A complete listing used by the report integration test.".to_owned(),
            address: Address {
                line1: format!("1 Report Way {}", testing::unique_street_code()),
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
        };
        let listing = ListingService::new(Arc::new(PostgresListingStore::new(pool.clone())))
            .create_listing(host, input)
            .await
            .expect("create listing")
            .id;
        let mut world = Self {
            _exclusive: exclusive,
            service: ReportService::new(
                Arc::new(PostgresReportStore::new(pool.clone())),
                testing::proof_service(pool.clone()),
            ),
            pool: pool.clone(),
            superuser,
            host,
            guest,
            admin,
            listing,
            booking: Uuid::nil(),
            conversation: Uuid::nil(),
        };
        world.make_admin(admin).await;
        world
            .sql(
                "UPDATE app.listings SET status = 'published', host_name = 'Hana Host' WHERE id = $1",
                listing,
            )
            .await;
        world
            .sql(
                "INSERT INTO app.account_names (account_id, display_name) VALUES ($1, 'Gil Guest')
	       ON CONFLICT (account_id) DO UPDATE SET display_name = excluded.display_name",
                guest,
            )
            .await;
        let start = Utc::now().date_naive() + Days::new(20);
        let booking = BookingService::new(Arc::new(PostgresBookingStore::new(pool.clone())))
            .create_booking(
                guest,
                CreateBookingInput {
                    listing_id: listing,
                    starts_on: start,
                    ends_on: start + Days::new(2),
                    expected_total_cents: None,
                    can_take_payment: false,
                },
            )
            .await
            .expect("create booking");
        world.booking = booking.id;
        let target = OpenTarget {
            listing_id: listing,
            ..OpenTarget::default()
        };
        world.conversation = messages::Store::open(
            &PostgresMessageStore::new(pool),
            guest,
            Uuid::new_v4(),
            target,
            Utc::now(),
        )
        .await
        .expect("open conversation");
        Some(world)
    }

    async fn sql(&self, statement: &'static str, id: Uuid) {
        sqlx::query(statement)
            .bind(id)
            .execute(&self.superuser)
            .await
            .expect("administer");
    }

    async fn make_admin(&self, account: Uuid) {
        sqlx::query(MAKE_ADMIN)
            .bind(account)
            .bind(format!("{account}@example.test"))
            .execute(&self.superuser)
            .await
            .expect("make admin");
    }

    async fn remove_admins(&self) {
        for account in [self.admin, self.host] {
            self.sql(
                "DELETE FROM app.admin_accounts WHERE account_id = $1",
                account,
            )
            .await;
        }
    }

    async fn file(&self, reporter: Uuid, submission: Submission) -> Result<Receipt, Error> {
        let submission = Submission {
            details: "Something happened.".to_owned(),
            ..submission
        };
        self.service.file(reporter, submission).await
    }

    async fn stay_began_days_ago(&self, days: i64, status: &str) {
        let today = Utc::now().date_naive();
        let start: NaiveDate = today - chrono::TimeDelta::days(days);
        sqlx::query(
            "UPDATE app.bookings SET status = $2::text, starts_on = $3, ends_on = $4,
		      completed_at = CASE WHEN $2::text = 'completed' THEN now() END WHERE id = $1",
        )
        .bind(self.booking)
        .bind(status)
        .bind(start)
        .bind(start + Days::new(2))
        .execute(&self.superuser)
        .await
        .expect("move stay");
    }

    async fn open_about(&self, subject: Uuid) -> Vec<Report> {
        self.service
            .list(self.admin, true)
            .await
            .expect("list reports")
            .into_iter()
            .filter(|report| report.subject_id == subject)
            .collect()
    }

    fn about(&self, target: Target, reason: Reason) -> Submission {
        Submission {
            target,
            reason,
            ..Submission::default()
        }
    }

    fn by_listing(&self, target: Target, reason: Reason) -> Submission {
        Submission {
            listing_id: self.listing,
            ..self.about(target, reason)
        }
    }

    fn by_booking(&self, target: Target, reason: Reason) -> Submission {
        Submission {
            booking_id: self.booking,
            ..self.about(target, reason)
        }
    }

    fn by_conversation(&self, target: Target, reason: Reason) -> Submission {
        Submission {
            conversation_id: self.conversation,
            ..self.about(target, reason)
        }
    }

    async fn clear_queue(&self) {
        self.sql(
            "DELETE FROM app.user_reports WHERE reporter_id = $1",
            self.guest,
        )
        .await;
        self.sql(
            "DELETE FROM app.user_reports WHERE reporter_id = $1",
            self.host,
        )
        .await;
        self.remove_admins().await;
    }

    fn inbox(&self) -> PostgresNotificationStore {
        PostgresNotificationStore::new(self.pool.clone())
    }

    async fn queue_alerts(&self) -> Vec<TeamAlert> {
        self.inbox()
            .queue_team_alerts()
            .await
            .expect("queue alerts")
    }

    async fn notices(&self, recipient: Uuid, report: Uuid) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM app.notifications WHERE account_id = $1 AND event_key = $2",
        )
        .bind(recipient)
        .bind(format!("user_report_filed:{report}"))
        .fetch_one(&self.superuser)
        .await
        .expect("count notices")
    }
}

#[tokio::test]
async fn a_listing_a_host_and_a_guest_can_each_be_reported_and_reviewed() {
    let Some(w) = World::new().await else {
        return;
    };
    w.stay_began_days_ago(3, "confirmed").await;
    w.file(w.guest, w.by_listing(Target::LISTING, Reason::INACCURATE))
        .await
        .expect("report the listing");
    w.file(w.guest, w.by_booking(Target::HOST, Reason::HARASSMENT))
        .await
        .expect("report the host");
    w.file(
        w.host,
        w.by_conversation(Target::GUEST, Reason::PROPERTY_DAMAGE),
    )
    .await
    .expect("report the guest");

    let about_host = w.open_about(w.host).await;
    assert_eq!(about_host.len(), 2);
    for report in about_host {
        assert_eq!(report.subject_name, "Hana Host");
        assert_eq!(report.reporter_name, "Gil Guest");
        assert_eq!(report.listing_title, "Report House");
        assert_eq!(report.subject_reports, 2);
    }
    let about_guest = w.open_about(w.guest).await;
    assert_eq!(about_guest.len(), 1);
    assert_eq!(about_guest[0].subject_name, "Gil Guest");
    assert!(about_guest[0].from_conversation);

    let target = about_guest[0].id;
    let warned = Decision {
        outcome: Status::ACTIONED,
        note: "Warned.".to_owned(),
    };
    w.service
        .resolve(w.admin, target, warned)
        .await
        .expect("resolve");
    let again = Decision {
        outcome: Status::DISMISSED,
        ..Decision::default()
    };
    let twice = w.service.resolve(w.admin, target, again).await;
    assert!(matches!(twice, Err(Error::ReportNotFound)), "{twice:?}");
    assert!(w.open_about(w.guest).await.is_empty());
    let closed = w.service.list(w.admin, false).await.expect("list closed");
    let report = closed
        .iter()
        .find(|report| report.id == target)
        .expect("the closed report");
    assert_eq!(report.status, Status::ACTIONED);
    assert_eq!(report.note, "Warned.");
    assert!(report.resolved_at.is_some());
    w.clear_queue().await;
}

#[tokio::test]
async fn a_listing_can_be_reported_as_not_a_real_place() {
    let Some(w) = World::new().await else {
        return;
    };
    w.file(w.guest, w.by_listing(Target::LISTING, Reason::NOT_REAL))
        .await
        .expect("report the listing");
    w.clear_queue().await;
}

#[tokio::test]
async fn every_way_of_pointing_at_a_host_or_guest_finds_them() {
    for case in 0..3 {
        let Some(w) = World::new().await else {
            return;
        };
        let (reporter, submission, subject) = match case {
            0 => (w.guest, w.by_listing(Target::HOST, Reason::SCAM), w.host),
            1 => (
                w.guest,
                w.by_conversation(Target::HOST, Reason::SCAM),
                w.host,
            ),
            _ => (w.host, w.by_booking(Target::GUEST, Reason::SCAM), w.guest),
        };
        w.file(reporter, submission).await.expect("file");
        assert_eq!(w.open_about(subject).await.len(), 1, "case {case}");
        w.clear_queue().await;
    }
}

#[tokio::test]
async fn damage_can_only_be_reported_once_a_confirmed_stay_has_reached_check_in() {
    let cases = [
        (-10, "confirmed", false),
        (3, "requested", false),
        (3, "pending", false),
        (3, "cancelled", false),
        (1, "confirmed", true),
        (5, "completed", true),
    ];
    for (days_ago, status, reportable) in cases {
        let Some(w) = World::new().await else {
            return;
        };
        w.stay_began_days_ago(days_ago, status).await;
        for submission in [
            w.by_booking(Target::GUEST, Reason::PROPERTY_DAMAGE),
            w.by_conversation(Target::GUEST, Reason::PROPERTY_DAMAGE),
        ] {
            match w.file(w.host, submission).await {
                Ok(_) => assert!(reportable, "{status} {days_ago}"),
                Err(error) => assert!(
                    !reportable && matches!(error, Error::StayNotStarted),
                    "{status} {days_ago}: {error}"
                ),
            }
            w.sql(
                "DELETE FROM app.user_reports WHERE subject_id = $1",
                w.guest,
            )
            .await;
        }
        let store = PostgresMessageStore::new(w.pool.clone());
        for (viewer, want) in [(w.host, reportable), (w.guest, false)] {
            let summary = messages::Store::get(&store, viewer, w.conversation)
                .await
                .expect("summary");
            assert_eq!(summary.damage_reportable, want, "{status} {days_ago}");
        }
        w.clear_queue().await;
    }
}

#[tokio::test]
async fn people_can_only_report_those_they_have_dealt_with() {
    let Some(w) = World::new().await else {
        return;
    };
    let stranger = testing::signed_up_account(&w.pool).await;
    let cases = [
        (
            "stranger with a booking id",
            stranger,
            w.by_booking(Target::GUEST, Reason::SCAM),
        ),
        (
            "stranger with a conversation id",
            stranger,
            w.by_conversation(Target::HOST, Reason::SCAM),
        ),
        (
            "guest reporting themself as guest",
            w.guest,
            w.by_booking(Target::GUEST, Reason::SCAM),
        ),
        (
            "host reporting as the guest side",
            w.host,
            w.by_booking(Target::HOST, Reason::SCAM),
        ),
        (
            "missing listing",
            stranger,
            Submission {
                listing_id: Uuid::new_v4(),
                ..w.about(Target::LISTING, Reason::SCAM)
            },
        ),
    ];
    for (name, reporter, submission) in cases {
        let filed = w.file(reporter, submission).await;
        assert!(
            matches!(filed, Err(Error::TargetNotFound)),
            "{name}: {filed:?}"
        );
    }
    let own = w
        .file(w.host, w.by_listing(Target::LISTING, Reason::SCAM))
        .await;
    assert!(matches!(own, Err(Error::OwnReport)), "{own:?}");
    w.clear_queue().await;
}

#[tokio::test]
async fn a_second_open_report_is_refused_until_the_first_is_closed() {
    let Some(w) = World::new().await else {
        return;
    };
    w.file(w.guest, w.by_booking(Target::HOST, Reason::SCAM))
        .await
        .expect("first report");
    let again = w.by_conversation(Target::HOST, Reason::UNSAFE);
    let second = w.file(w.guest, again.clone()).await;
    assert!(matches!(second, Err(Error::AlreadyReported)), "{second:?}");
    let open = w.open_about(w.host).await;
    let dismiss = Decision {
        outcome: Status::DISMISSED,
        ..Decision::default()
    };
    w.service
        .resolve(w.admin, open[0].id, dismiss)
        .await
        .expect("resolve");
    w.file(w.guest, again).await.expect("after closing");
    w.clear_queue().await;
}

#[tokio::test]
async fn the_database_hides_reports_from_the_reported_person_and_strangers() {
    let Some(w) = World::new().await else {
        return;
    };
    w.file(w.guest, w.by_listing(Target::LISTING, Reason::SCAM))
        .await
        .expect("file");
    let report = w.open_about(w.host).await[0].id;
    w.make_admin(w.host).await;
    let stranger = testing::signed_up_account(&w.pool).await;
    for (name, viewer, want) in [
        ("reporter", w.guest, 1_i64),
        ("reported, even as admin", w.host, 0),
        ("stranger", stranger, 0),
        ("an admin who is not them", w.admin, 1),
    ] {
        let mut tx = db::user_tx(&w.pool, viewer).await.expect("begin");
        let seen: i64 = sqlx::query_scalar("SELECT count(*) FROM app.user_reports WHERE id = $1")
            .bind(report)
            .fetch_one(&mut *tx)
            .await
            .expect("count");
        assert_eq!(seen, want, "{name}");
    }
    let dismiss = Decision {
        outcome: Status::DISMISSED,
        ..Decision::default()
    };
    let closed = w.service.resolve(w.host, report, dismiss).await;
    assert!(matches!(closed, Err(Error::ReportNotFound)), "{closed:?}");
    w.clear_queue().await;
}

#[tokio::test]
async fn the_database_refuses_a_forged_report() {
    let Some(w) = World::new().await else {
        return;
    };
    let stranger = testing::signed_up_account(&w.pool).await;
    let mut tx = db::user_tx(&w.pool, stranger).await.expect("begin");
    let forged = sqlx::query(
        "INSERT INTO app.user_reports
			   (id, reporter_id, subject_id, target, listing_id, booking_id, listing_title, reporter_name, subject_name, reason, details)
			 VALUES ($1, $2, $3, 'guest', $4, $5, 'Report House', 'Nobody', 'Gil Guest', 'scam', 'Made up.')",
    )
    .bind(Uuid::new_v4())
    .bind(stranger)
    .bind(w.guest)
    .bind(w.listing)
    .bind(w.booking)
    .execute(&mut *tx)
    .await;
    assert!(forged.is_err());
    w.clear_queue().await;
}

#[tokio::test]
async fn the_team_is_told_once_about_a_new_report_without_its_details() {
    let Some(w) = World::new().await else {
        return;
    };
    let _queue = testing::TEAM_ALERT_QUEUE.lock().await;
    w.file(w.guest, w.by_booking(Target::HOST, Reason::HARASSMENT))
        .await
        .expect("file");
    let report = w.open_about(w.host).await[0].id;

    let told: Vec<_> = w
        .queue_alerts()
        .await
        .into_iter()
        .filter(|alert| {
            alert.recipient == w.admin
                && alert.kind.as_str() == "user_report_filed"
                && alert.body == "Review the report about a host at Report House."
        })
        .collect();
    let alert = told.first().expect("an alert for the admin");
    assert!(alert.for_team);
    assert_eq!(alert.title, "A new safety report");
    w.queue_alerts().await;
    assert_eq!(w.notices(w.admin, report).await, 1);
    assert_eq!(w.notices(w.guest, report).await, 0);

    sqlx::query(
        "UPDATE app.notifications SET emailed_at = now()
	       WHERE emailed_at IS NULL AND NOT (account_id = $1 AND event_key IS NOT DISTINCT FROM $2)",
    )
    .bind(w.admin)
    .bind(format!("user_report_filed:{report}"))
    .execute(&w.superuser)
    .await
    .expect("mark emailed");
    let waiting = w
        .inbox()
        .awaiting_email(200, true)
        .await
        .expect("awaiting email");
    let email = waiting
        .iter()
        .find(|email| email.account_id == w.admin && email.kind.as_str() == "user_report_filed")
        .expect("an email waiting for the team");
    assert_eq!(email.team_email, format!("{}@example.test", w.admin));
    w.clear_queue().await;
}

#[tokio::test]
async fn a_reported_admin_is_not_told_about_their_own_report() {
    let Some(w) = World::new().await else {
        return;
    };
    let _queue = testing::TEAM_ALERT_QUEUE.lock().await;
    w.make_admin(w.host).await;
    w.file(w.guest, w.by_listing(Target::LISTING, Reason::SCAM))
        .await
        .expect("file");
    let report = w.open_about(w.host).await[0].id;
    w.queue_alerts().await;
    assert_eq!(w.notices(w.host, report).await, 0);
    assert_eq!(w.notices(w.admin, report).await, 1);
    w.clear_queue().await;
}
