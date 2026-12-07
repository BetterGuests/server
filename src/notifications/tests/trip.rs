use std::sync::Arc;

use sqlx::PgPool;
use uuid::Uuid;

use super::super::*;
use super::database::listing;
use crate::listings::{self, ListingService, PostgresListingStore, PublishedListingReader};
use crate::messages::{self, Draft, MessageService, PostgresMessageStore};
use crate::reviews::{self, Categories, CreateReviewInput, PostgresReviewStore, ReviewService};
use crate::stays::{
    self, ArrivalDetails, DEFAULT_CHECK_IN_TIME, DEFAULT_CHECK_OUT_TIME, DEFAULT_TIME_ZONE,
    GuideInput, Phase, PostgresStayStore, Schedule, StayService,
};
use crate::{db, testing};

struct Silent;

impl Publisher for Silent {
    fn publish(&self, _: Uuid, _: &str, _: &Event) {}
}

struct Trip {
    pool: PgPool,
    admin: PgPool,
    host: Uuid,
    guest: Uuid,
    stranger: Uuid,
    listing_id: Uuid,
    booking_id: Uuid,
    stays: Arc<StayService>,
    reviews: Arc<ReviewService>,
    inbox: NotificationService,
    journey: JourneyService,
    messages: MessageService,
}

const SOON_CHECK_OUT: &str = "UPDATE app.listings
	 SET time_zone = 'America/Phoenix', check_out_time = (least(
		(now() AT TIME ZONE 'America/Phoenix') + interval '1 hour',
		date_trunc('day', now() AT TIME ZONE 'America/Phoenix') + interval '23 hours 59 minutes'))::time
	 WHERE id = $1";
const SOON_LAST_DAY: &str = "UPDATE app.bookings
	 SET ends_on = (least(
			(now() AT TIME ZONE 'America/Phoenix') + interval '1 hour',
			date_trunc('day', now() AT TIME ZONE 'America/Phoenix') + interval '23 hours 59 minutes'))::date,
	     starts_on = (least(
			(now() AT TIME ZONE 'America/Phoenix') + interval '1 hour',
			date_trunc('day', now() AT TIME ZONE 'America/Phoenix') + interval '23 hours 59 minutes'))::date - 2
	 WHERE id = $1";

impl Trip {
    async fn new() -> Option<Self> {
        let pool = testing::pool().await?;
        let admin = testing::superuser_pool().await?;
        let stay_store = Arc::new(PostgresStayStore::new(pool.clone()));
        let store = Arc::new(PostgresNotificationStore::new(pool.clone()));
        let stays = Arc::new(StayService::new(stay_store.clone(), stay_store));
        let reviews = Arc::new(ReviewService::new(Arc::new(PostgresReviewStore::new(
            pool.clone(),
        ))));
        let (host, guest, stranger) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        for account in [host, guest, stranger] {
            testing::sign_up(&pool, account).await;
        }
        let journey = JourneyService::new(
            Arc::new(testing::OwnJourneys::new(pool.clone(), host)),
            Arc::new(Silent),
        );
        journey.with_lifecycle(stays.clone(), reviews.clone());
        let line1 = format!("1 Trip Way {}", testing::unique_street_code());
        let listing_id = listing(&pool, host, "Trip Flow House", &line1, "Phoenix").await;
        let trip = Trip {
            inbox: NotificationService::new(store),
            messages: MessageService::new(Arc::new(PostgresMessageStore::new(pool.clone()))),
            pool,
            admin,
            host,
            guest,
            stranger,
            listing_id,
            booking_id: Uuid::new_v4(),
            stays,
            reviews,
            journey,
        };
        trip.must(
            host,
            "UPDATE app.listings SET status = 'published' WHERE id = $1",
            &[listing_id],
        )
        .await;
        trip.must(
            guest,
            "INSERT INTO app.account_names (account_id, display_name) VALUES ($1, 'Maria S.')",
            &[guest],
        )
        .await;
        trip.must(
            guest,
            "INSERT INTO app.bookings (id, listing_id, guest_id, status, starts_on, ends_on)
			 VALUES ($1, $2, $3, 'requested', CURRENT_DATE - 1, CURRENT_DATE + 2)",
            &[trip.booking_id, listing_id, guest],
        )
        .await;
        trip.administer(
            "UPDATE app.bookings SET status = 'confirmed' WHERE id = $1",
            trip.booking_id,
        )
        .await;
        Some(trip)
    }

    async fn run_as(
        &self,
        user: Uuid,
        statement: &'static str,
        arguments: &[Uuid],
    ) -> Result<u64, sqlx::Error> {
        let mut tx = db::user_tx(&self.pool, user).await?;
        let mut query = sqlx::query(statement);
        for argument in arguments {
            query = query.bind(*argument);
        }
        let affected = query.execute(&mut *tx).await?.rows_affected();
        tx.commit().await?;
        Ok(affected)
    }

    async fn must(&self, user: Uuid, statement: &'static str, arguments: &[Uuid]) {
        self.run_as(user, statement, arguments)
            .await
            .expect(statement);
    }

    async fn administer(&self, statement: &'static str, id: Uuid) {
        sqlx::query(statement)
            .bind(id)
            .execute(&self.admin)
            .await
            .expect(statement);
    }

    async fn count_as(&self, user: Uuid, statement: &'static str, id: Uuid) -> i64 {
        let mut tx = db::user_tx(&self.pool, user).await.expect("begin");
        sqlx::query_scalar(statement)
            .bind(id)
            .fetch_one(&mut *tx)
            .await
            .expect(statement)
    }

    async fn sweep(&self) {
        self.journey.sweep().await.expect("sweep");
    }

    async fn kinds(&self, user: Uuid) -> Vec<Kind> {
        self.inbox
            .list(user)
            .await
            .expect("inbox")
            .notifications
            .into_iter()
            .filter(|item| item.booking_id == self.booking_id)
            .map(|item| item.kind)
            .collect()
    }

    async fn expect_kinds(&self, user: Uuid, wanted: &[Kind]) {
        let found = self.kinds(user).await;
        for kind in wanted {
            assert!(found.contains(kind), "missing {kind} in {found:?}");
        }
    }

    fn guide(&self) -> GuideInput {
        GuideInput {
            schedule: Schedule {
                check_in_time: DEFAULT_CHECK_IN_TIME.to_owned(),
                check_out_time: DEFAULT_CHECK_OUT_TIME.to_owned(),
                time_zone: DEFAULT_TIME_ZONE.to_owned(),
            },
            details: ArrivalDetails::default(),
        }
    }

    async fn review(
        &self,
        author: Uuid,
        rating: i64,
        comment: &str,
        categories: Option<Categories>,
    ) -> Result<reviews::Review, reviews::Error> {
        self.reviews
            .create_review(
                author,
                CreateReviewInput {
                    booking_id: self.booking_id,
                    rating,
                    comment: comment.to_owned(),
                    categories,
                },
            )
            .await
    }
}

#[tokio::test]
async fn a_whole_trip_from_confirmation_to_published_reviews() {
    let Some(trip) = Trip::new().await else {
        return;
    };
    let (host, guest, stranger) = (trip.host, trip.guest, trip.stranger);

    trip.sweep().await;
    trip.expect_kinds(guest, &[Kind::BOOKING_CONFIRMED, Kind::CHECK_IN_OPEN])
        .await;
    trip.expect_kinds(host, &[Kind::BOOKING_CONFIRMED, Kind::ARRIVAL_GUIDE_NEEDED])
        .await;

    let mut guide = trip.guide();
    guide.details.entry_instructions = "Side gate".to_owned();
    guide.details.entry_code = "4821".to_owned();
    let refused = trip
        .stays
        .save_guide(guest, trip.listing_id, guide.clone())
        .await;
    assert!(matches!(refused, Err(stays::Error::ListingNotFound)));
    trip.stays
        .save_guide(host, trip.listing_id, guide)
        .await
        .expect("save guide");
    trip.sweep().await;
    trip.expect_kinds(guest, &[Kind::ARRIVAL_READY]).await;

    let peeked = trip.stays.stay(stranger, trip.booking_id).await;
    assert!(matches!(peeked, Err(stays::Error::StayNotFound)));
    let visible_codes = trip
        .count_as(
            stranger,
            "SELECT count(*) FROM app.listing_arrival_guides WHERE listing_id = $1",
            trip.listing_id,
        )
        .await;
    assert_eq!(visible_codes, 0);

    let view = trip
        .stays
        .check_in(guest, trip.booking_id)
        .await
        .expect("check in");
    assert_eq!(view.arrival.expect("arrival").entry_code, "4821");
    trip.sweep().await;
    trip.expect_kinds(host, &[Kind::GUEST_CHECKED_IN]).await;
    let early = trip.review(guest, 5, "Too soon", None).await;
    assert!(matches!(early, Err(reviews::Error::BookingNotReviewable)));

    let too_soon = trip.stays.check_out(guest, trip.booking_id).await;
    assert!(matches!(too_soon, Err(stays::Error::CheckOutClosed)));
    trip.administer(SOON_CHECK_OUT, trip.listing_id).await;
    trip.administer(SOON_LAST_DAY, trip.booking_id).await;
    let view = trip
        .stays
        .check_out(guest, trip.booking_id)
        .await
        .expect("check out");
    assert_eq!(view.phase, Phase::Completed);
    trip.sweep().await;
    trip.expect_kinds(host, &[Kind::GUEST_CHECKED_OUT]).await;

    trip.administer(
        "UPDATE app.bookings SET ends_on = CURRENT_DATE - 1, starts_on = CURRENT_DATE - 3 WHERE id = $1",
        trip.booking_id,
    )
    .await;
    trip.sweep().await;
    trip.expect_kinds(guest, &[Kind::REVIEW_INVITE]).await;
    trip.expect_kinds(host, &[Kind::REVIEW_INVITE]).await;

    let categories = Categories {
        cleanliness: Some(4),
        ..Categories::default()
    };
    trip.review(guest, 4, "Lovely house", Some(categories))
        .await
        .expect("guest review");
    let listed = trip
        .reviews
        .for_listing(trip.listing_id)
        .await
        .expect("listing reviews");
    assert_eq!(listed.count, 0);
    let host_side = trip
        .reviews
        .for_booking(host, trip.booking_id)
        .await
        .expect("host side");
    assert!(host_side.theirs.is_none());
    let forced = trip
        .run_as(
            guest,
            "UPDATE app.listing_reviews SET published_at = now() WHERE booking_id = $1",
            &[trip.booking_id],
        )
        .await;
    assert!(forced.is_err(), "a guest published their own review early");

    trip.review(host, 5, "Great guest", None)
        .await
        .expect("host review");
    let listed = trip
        .reviews
        .for_listing(trip.listing_id)
        .await
        .expect("listing reviews");
    assert_eq!(listed.count, 1);
    assert_eq!(listed.average, 4.0);
    assert_eq!(listed.reviews[0].author_name, "Maria S.");
    assert_eq!(listed.categories.cleanliness, Some(4.0));
    let public: listings::PublicListing = PostgresListingStore::new(trip.pool.clone())
        .get_published(trip.listing_id)
        .await
        .expect("public listing");
    let rating = public.rating.expect("rating");
    assert_eq!((rating.count, rating.average), (1, 4.0));
    assert_eq!(public.check_in_time, DEFAULT_CHECK_IN_TIME);
    let about = trip.reviews.about_me(guest).await.expect("about guest");
    assert_eq!((about.count, about.average), (1, 5.0));
    let unrelated = trip
        .reviews
        .about_me(stranger)
        .await
        .expect("about stranger");
    assert_eq!(unrelated.count, 0);
    let leaked = trip
        .count_as(
            stranger,
            "SELECT count(*) FROM app.guest_reviews WHERE guest_id = $1",
            guest,
        )
        .await;
    assert_eq!(leaked, 0);

    trip.sweep().await;
    trip.expect_kinds(guest, &[Kind::REVIEW_PUBLISHED]).await;
    let before = trip.kinds(guest).await.len();
    trip.sweep().await;
    assert_eq!(trip.kinds(guest).await.len(), before);

    let threads = trip.messages.list(guest).await.expect("threads");
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0].unread_count, 0);
    let page = trip
        .messages
        .messages(host, threads[0].id, None, 50)
        .await
        .expect("messages");
    assert_eq!(page.messages.len(), 4, "{:?}", page.messages);
    for message in &page.messages {
        assert_eq!(message.sender_role, messages::Role::System);
        assert_eq!(message.booking_id, Some(trip.booking_id));
    }
    trip.messages
        .send(
            guest,
            threads[0].id,
            Draft {
                body: "Thanks again".to_owned(),
                ..Draft::default()
            },
        )
        .await
        .expect("thanks");
    let forged = trip
        .run_as(
            guest,
            "INSERT INTO app.messages (id, conversation_id, sender_id, body, created_at, booking_id, event_kind)
			 VALUES ($1, $2, NULL, 'fake', now(), $3, 'fake_event')",
            &[Uuid::new_v4(), threads[0].id, trip.booking_id],
        )
        .await;
    assert!(forged.is_err(), "a guest forged a system message");

    let inbox = trip.inbox.list(guest).await.expect("inbox");
    assert!(inbox.unread_count > 0);
    let foreign = trip
        .inbox
        .mark_read(stranger, inbox.notifications[0].id)
        .await;
    assert!(matches!(foreign, Err(Error::NotificationNotFound)));
    trip.inbox.mark_all_read(guest).await.expect("mark all");
    assert_eq!(trip.inbox.list(guest).await.expect("inbox").unread_count, 0);
}

#[tokio::test]
async fn nothing_can_pull_a_listing_or_a_booking_out_from_under_a_guest() {
    let Some(trip) = Trip::new().await else {
        return;
    };
    let listing_service =
        ListingService::new(Arc::new(PostgresListingStore::new(trip.pool.clone())));

    let deleted = listing_service
        .delete_listing(trip.host, trip.listing_id)
        .await;
    assert!(
        matches!(&deleted, Err(error) if error.is_listing_in_use()),
        "deleted a listing mid trip: {deleted:?}"
    );

    for attack in [
        "DELETE FROM app.listings WHERE id = $1",
        "UPDATE app.listings SET status = 'draft' WHERE id = $1",
        "UPDATE app.listings SET status = 'paused' WHERE id = $1",
        "UPDATE app.bookings SET status = 'cancelled' WHERE listing_id = $1",
        "UPDATE app.bookings SET ends_on = CURRENT_DATE WHERE listing_id = $1",
        "UPDATE app.bookings SET guest_id = app.current_user_id() WHERE listing_id = $1",
    ] {
        let affected = trip.run_as(trip.host, attack, &[trip.listing_id]).await;
        assert!(
            !matches!(affected, Ok(rows) if rows != 0),
            "the host changed rows: {attack}"
        );
    }

    let view = trip
        .stays
        .stay(trip.guest, trip.booking_id)
        .await
        .expect("stay");
    assert_eq!(view.phase, Phase::CheckInOpen);

    let mut guide = trip.guide();
    guide.details.entry_instructions = "Use the new keypad".to_owned();
    trip.stays
        .save_guide(trip.host, trip.listing_id, guide.clone())
        .await
        .expect("entry details must stay editable mid trip");
    guide.schedule.check_out_time = "10:30".to_owned();
    let moved = trip
        .stays
        .save_guide(trip.host, trip.listing_id, guide)
        .await;
    assert!(matches!(moved, Err(stays::Error::ScheduleLocked)));
}
