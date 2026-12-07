use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, PgPool, Row};
use uuid::Uuid;

use super::{
    Booking, CachedSummary, Categories, CategoryAverages, ConversationGuest, Error, GuestReviews,
    ListingReviews, MISSING_GUEST_NAME, MISSING_HOST_NAME, NewReview, PendingReview, REVIEW_WINDOW,
    Review, Role, Store, SummaryState, SummaryStore, SummarySubject,
};
use crate::db;

const UNIQUE_VIOLATION_CODE: &str = "23505";

macro_rules! stay_review_columns {
    () => {
        "r.id, r.booking_id, r.listing_id, 'guest', COALESCE(r.author_name, ''), r.rating, r.comment,
	r.cleanliness, r.accuracy, r.check_in, r.communication, r.location, r.value, r.created_at, r.published_at"
    };
}

macro_rules! public_listing_reviews {
    () => {
        "r.listing_id = $1 AND r.published_at IS NOT NULL
	AND EXISTS (
		SELECT 1 FROM app.listings l
		WHERE l.id = r.listing_id AND l.status = 'published' AND NOT app.listing_taken_down(l.id)
	)"
    };
}

macro_rules! guest_review_columns {
    () => {
        "g.id, g.booking_id, g.listing_id, 'host', COALESCE(g.author_name, ''), g.rating, g.comment,
	NULL::integer, NULL::integer, NULL::integer, NULL::integer, NULL::integer, NULL::integer, g.created_at, g.published_at"
    };
}

const BOOKING_REVIEWS: &str = concat!(
    "SELECT ",
    stay_review_columns!(),
    " FROM app.listing_reviews r WHERE r.booking_id = $1
			 UNION ALL
			 SELECT ",
    guest_review_columns!(),
    " FROM app.guest_reviews g WHERE g.booking_id = $1"
);

const LISTING_AVERAGES: &str = concat!(
    "SELECT count(*)::integer, COALESCE(round(avg(rating), 2), 0)::float8,
			        round(avg(cleanliness), 2)::float8, round(avg(accuracy), 2)::float8,
			        round(avg(check_in), 2)::float8, round(avg(communication), 2)::float8,
			        round(avg(location), 2)::float8, round(avg(value), 2)::float8
			 FROM app.listing_reviews r WHERE ",
    public_listing_reviews!()
);

const LISTING_REVIEWS: &str = concat!(
    "SELECT ",
    stay_review_columns!(),
    " FROM app.listing_reviews r
			 WHERE ",
    public_listing_reviews!(),
    "
			 ORDER BY r.created_at DESC, r.id
			 LIMIT $2"
);

const LISTINGS_REVIEWS: &str = concat!(
    "SELECT l.title, ",
    stay_review_columns!(),
    "
			 FROM app.listing_reviews r
			 JOIN app.listings l ON l.id = r.listing_id
			 WHERE r.listing_id = ANY($1) AND r.published_at IS NOT NULL
			   AND l.status = 'published' AND NOT app.listing_taken_down(l.id)
			 ORDER BY r.created_at DESC, r.id
			 LIMIT $2"
);

const GUEST_REVIEWS: &str = concat!(
    "SELECT ",
    guest_review_columns!(),
    " FROM app.guest_reviews g
			 WHERE g.guest_id = $1 AND g.published_at IS NOT NULL
			 ORDER BY g.created_at DESC, g.id
			 LIMIT $2"
);

const LISTING_FINGERPRINT: &str = concat!(
    "SELECT md5(coalesce(string_agg(r.id::text, ',' ORDER BY r.id::text), '')), count(*)::integer
		          FROM app.listing_reviews r WHERE ",
    public_listing_reviews!()
);

const LISTING_CACHE: &str = "SELECT fingerprint, review_count, summary, updated_at, checked_at FROM app.review_summaries WHERE listing_id = $1";

const GUEST_FINGERPRINT: &str =
    "SELECT md5(coalesce(string_agg(g.id::text, ',' ORDER BY g.id::text), '')), count(*)::integer
		          FROM app.guest_reviews g WHERE g.guest_id = $1 AND g.published_at IS NOT NULL";

const GUEST_CACHE: &str = "SELECT fingerprint, review_count, summary, updated_at, checked_at FROM app.review_summaries WHERE guest_id = $1";

const SAVE_SUMMARY: &str = "SELECT app.save_review_summary($1, $2, $3, $4, $5)";

fn failed(context: &'static str) -> impl Fn(sqlx::Error) -> Error {
    move |source| Error::Database { context, source }
}

fn score(row: &PgRow, index: usize) -> Result<Option<i64>, sqlx::Error> {
    Ok(row.try_get::<Option<i32>, _>(index)?.map(i64::from))
}

fn scan_review(row: &PgRow, first: usize) -> Result<Review, sqlx::Error> {
    let role: &str = row.try_get(first + 3)?;
    let scores = Categories {
        cleanliness: score(row, first + 7)?,
        accuracy: score(row, first + 8)?,
        check_in: score(row, first + 9)?,
        communication: score(row, first + 10)?,
        location: score(row, first + 11)?,
        value: score(row, first + 12)?,
    };
    Ok(Review {
        id: row.try_get(first)?,
        booking_id: row.try_get(first + 1)?,
        listing_id: row.try_get(first + 2)?,
        listing_title: String::new(),
        author_role: if role == "host" {
            Role::Host
        } else {
            Role::Guest
        },
        author_name: row.try_get(first + 4)?,
        rating: i64::from(row.try_get::<i32, _>(first + 5)?),
        comment: row.try_get(first + 6)?,
        categories: Some(scores).filter(|scores| *scores != Categories::default()),
        created_at: row.try_get(first + 13)?,
        published_at: row.try_get(first + 14)?,
    })
}

fn scan_reviews(rows: &[PgRow]) -> Result<Vec<Review>, sqlx::Error> {
    rows.iter().map(|row| scan_review(row, 0)).collect()
}

fn scan_titled_review(row: &PgRow) -> Result<Review, sqlx::Error> {
    Ok(Review {
        listing_title: row.try_get(0)?,
        ..scan_review(row, 1)?
    })
}

fn scan_listing_averages(row: &PgRow) -> Result<ListingReviews, sqlx::Error> {
    Ok(ListingReviews {
        count: i64::from(row.try_get::<i32, _>(0)?),
        average: row.try_get(1)?,
        categories: CategoryAverages {
            cleanliness: row.try_get(2)?,
            accuracy: row.try_get(3)?,
            check_in: row.try_get(4)?,
            communication: row.try_get(5)?,
            location: row.try_get(6)?,
            value: row.try_get(7)?,
        },
        reviews: Vec::new(),
    })
}

type CachedRow = (String, i32, String, DateTime<Utc>, DateTime<Utc>);

async fn read_summary_state(
    connection: &mut PgConnection,
    subject: SummarySubject,
    subject_id: Uuid,
) -> Result<SummaryState, Error> {
    let (reviews, cache) = match subject {
        SummarySubject::Listing => (LISTING_FINGERPRINT, LISTING_CACHE),
        SummarySubject::Guest => (GUEST_FINGERPRINT, GUEST_CACHE),
    };
    let fingerprint = failed("review summary state: fingerprint reviews");
    let (hash, count): (String, i32) = sqlx::query_as(reviews)
        .bind(subject_id)
        .fetch_one(&mut *connection)
        .await
        .map_err(fingerprint)?;
    let cached: Option<CachedRow> = sqlx::query_as(cache)
        .bind(subject_id)
        .fetch_optional(connection)
        .await
        .map_err(failed("review summary state: load cached summary"))?;
    Ok(SummaryState {
        fingerprint: hash,
        review_count: i64::from(count),
        cached: cached.map(
            |(fingerprint, review_count, summary, updated_at, checked_at)| CachedSummary {
                fingerprint,
                review_count: i64::from(review_count),
                summary,
                updated_at,
                checked_at,
            },
        ),
    })
}

#[derive(Clone)]
pub struct PostgresReviewStore {
    pool: PgPool,
}

impl PostgresReviewStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl Store for PostgresReviewStore {
    async fn booking(&self, actor_id: Uuid, booking_id: Uuid) -> Result<Booking, Error> {
        let load = failed("load booking");
        let mut tx = db::user_tx(&self.pool, actor_id).await.map_err(&load)?;
        let row = sqlx::query(
            "SELECT b.id, b.listing_id, l.title, b.guest_id, l.host_id,
			        COALESCE(n.display_name, ''), COALESCE(l.host_name, ''), b.status, b.completed_at
			 FROM app.bookings b
			 JOIN app.listings l ON l.id = b.listing_id
			 LEFT JOIN app.account_names n ON n.account_id = b.guest_id
			 WHERE b.id = $1 AND (b.guest_id = $2 OR l.host_id = $2)",
        )
        .bind(booking_id)
        .bind(actor_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(&load)?
        .ok_or(Error::BookingNotFound)?;
        let booking = Booking {
            booking_id: row.try_get(0).map_err(&load)?,
            listing_id: row.try_get(1).map_err(&load)?,
            listing_title: row.try_get(2).map_err(&load)?,
            guest_id: row.try_get(3).map_err(&load)?,
            host_id: row.try_get(4).map_err(&load)?,
            guest_name: row.try_get(5).map_err(&load)?,
            host_name: row.try_get(6).map_err(&load)?,
            status: row.try_get(7).map_err(&load)?,
            completed_at: row.try_get(8).map_err(&load)?,
        };
        tx.commit().await.map_err(&load)?;
        Ok(booking)
    }

    async fn insert(&self, actor_id: Uuid, new_review: &NewReview) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, actor_id).await?;
        sqlx::query("INSERT INTO app.accounts (id) VALUES ($1) ON CONFLICT (id) DO NOTHING")
            .bind(actor_id)
            .execute(&mut *tx)
            .await
            .map_err(failed("ensure account"))?;
        let review = &new_review.review;
        let rating = i32::try_from(review.rating).unwrap_or(i32::MAX);
        let inserted = if review.author_role == Role::Host {
            sqlx::query(
                "INSERT INTO app.guest_reviews (id, booking_id, listing_id, host_id, guest_id, rating, comment, author_name, created_at)
				 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
            )
            .bind(review.id)
            .bind(review.booking_id)
            .bind(review.listing_id)
            .bind(new_review.host_id)
            .bind(new_review.guest_id)
            .bind(rating)
            .bind(&review.comment)
            .bind(&review.author_name)
            .bind(review.created_at)
            .execute(&mut *tx)
            .await
        } else {
            let scores = review.categories.unwrap_or_default();
            let narrowed =
                |score: Option<i64>| score.map(|score| i32::try_from(score).unwrap_or(i32::MAX));
            sqlx::query(
                "INSERT INTO app.listing_reviews
				     (id, listing_id, guest_id, booking_id, rating, comment, author_name, created_at, updated_at,
				      cleanliness, accuracy, check_in, communication, location, value)
				 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8, $9, $10, $11, $12, $13, $14)",
            )
            .bind(review.id)
            .bind(review.listing_id)
            .bind(new_review.guest_id)
            .bind(review.booking_id)
            .bind(rating)
            .bind(&review.comment)
            .bind(&review.author_name)
            .bind(review.created_at)
            .bind(narrowed(scores.cleanliness))
            .bind(narrowed(scores.accuracy))
            .bind(narrowed(scores.check_in))
            .bind(narrowed(scores.communication))
            .bind(narrowed(scores.location))
            .bind(narrowed(scores.value))
            .execute(&mut *tx)
            .await
        };
        if let Err(error) = inserted {
            if db::error_code(&error).as_deref() == Some(UNIQUE_VIOLATION_CODE) {
                return Err(Error::ReviewAlreadyExists);
            }
            return Err(failed("insert review")(error));
        }
        tx.commit().await?;
        Ok(())
    }

    async fn for_booking(&self, actor_id: Uuid, booking_id: Uuid) -> Result<Vec<Review>, Error> {
        let list = failed("list booking reviews");
        let mut tx = db::user_tx(&self.pool, actor_id).await.map_err(&list)?;
        let rows = sqlx::query(BOOKING_REVIEWS)
            .bind(booking_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(&list)?;
        let found = scan_reviews(&rows).map_err(&list)?;
        tx.commit().await.map_err(&list)?;
        Ok(found)
    }

    async fn for_listing(&self, listing_id: Uuid, limit: i64) -> Result<ListingReviews, Error> {
        let list = failed("list listing reviews");
        let mut tx = db::public_tx(&self.pool).await.map_err(&list)?;
        let averages = sqlx::query(LISTING_AVERAGES)
            .bind(listing_id)
            .fetch_one(&mut *tx)
            .await
            .and_then(|row| scan_listing_averages(&row))
            .map_err(failed("list listing reviews: summarize reviews"))?;
        let rows = sqlx::query(LISTING_REVIEWS)
            .bind(listing_id)
            .bind(limit)
            .fetch_all(&mut *tx)
            .await
            .map_err(&list)?;
        let reviews = scan_reviews(&rows).map_err(&list)?;
        tx.commit().await.map_err(&list)?;
        Ok(ListingReviews {
            reviews,
            ..averages
        })
    }

    async fn for_listings(&self, listing_ids: &[Uuid], limit: i64) -> Result<Vec<Review>, Error> {
        let list = failed("list reviews for listings");
        let mut tx = db::public_tx(&self.pool).await.map_err(&list)?;
        let rows = sqlx::query(LISTINGS_REVIEWS)
            .bind(listing_ids)
            .bind(limit)
            .fetch_all(&mut *tx)
            .await
            .map_err(&list)?;
        let found = rows
            .iter()
            .map(scan_titled_review)
            .collect::<Result<_, _>>()
            .map_err(&list)?;
        tx.commit().await.map_err(&list)?;
        Ok(found)
    }

    async fn about_guest(
        &self,
        actor_id: Uuid,
        guest_id: Uuid,
        limit: i64,
    ) -> Result<GuestReviews, Error> {
        let list = failed("list guest reviews");
        let mut tx = db::user_tx(&self.pool, actor_id).await.map_err(&list)?;
        let (count, average): (i32, f64) = sqlx::query_as(
            "SELECT count(*)::integer, COALESCE(round(avg(rating), 2), 0)::float8
			 FROM app.guest_reviews WHERE guest_id = $1 AND published_at IS NOT NULL",
        )
        .bind(guest_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(failed("list guest reviews: summarize guest reviews"))?;
        let rows = sqlx::query(GUEST_REVIEWS)
            .bind(guest_id)
            .bind(limit)
            .fetch_all(&mut *tx)
            .await
            .map_err(&list)?;
        let reviews = scan_reviews(&rows).map_err(&list)?;
        tx.commit().await.map_err(&list)?;
        Ok(GuestReviews {
            guest_name: String::new(),
            count: i64::from(count),
            average,
            reviews,
        })
    }

    async fn conversation_guest(
        &self,
        host_id: Uuid,
        conversation_id: Uuid,
    ) -> Result<ConversationGuest, Error> {
        let load = failed("load conversation guest");
        let mut tx = db::user_tx(&self.pool, host_id).await.map_err(&load)?;
        let found: Option<(Uuid, String)> = sqlx::query_as(
            "SELECT c.guest_id, COALESCE(n.display_name, '')
			 FROM app.conversations c
			 LEFT JOIN app.account_names n ON n.account_id = c.guest_id
			 WHERE c.id = $1 AND c.host_id = $2",
        )
        .bind(conversation_id)
        .bind(host_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(&load)?;
        let (guest_id, guest_name) = found.ok_or(Error::ConversationNotFound)?;
        tx.commit().await.map_err(&load)?;
        Ok(ConversationGuest {
            guest_id,
            guest_name,
        })
    }

    async fn pending(
        &self,
        actor_id: Uuid,
        completed_after: DateTime<Utc>,
        limit: i64,
    ) -> Result<Vec<PendingReview>, Error> {
        let list = failed("list pending reviews");
        let mut tx = db::user_tx(&self.pool, actor_id).await.map_err(&list)?;
        let rows: Vec<(Uuid, String, String, String, DateTime<Utc>)> = sqlx::query_as(
            "SELECT b.id, l.title,
			        CASE WHEN l.host_id = $1 THEN 'host' ELSE 'guest' END,
			        CASE WHEN l.host_id = $1 THEN COALESCE(n.display_name, $4) ELSE COALESCE(l.host_name, $5) END,
			        b.completed_at
			 FROM app.bookings b
			 JOIN app.listings l ON l.id = b.listing_id
			 LEFT JOIN app.account_names n ON n.account_id = b.guest_id
			 WHERE b.status = 'completed' AND b.completed_at > $2
			   AND (
			       (b.guest_id = $1 AND NOT EXISTS (SELECT 1 FROM app.listing_reviews r WHERE r.booking_id = b.id))
			       OR (l.host_id = $1 AND NOT EXISTS (SELECT 1 FROM app.guest_reviews g WHERE g.booking_id = b.id))
			   )
			 ORDER BY b.completed_at, b.id
			 LIMIT $3",
        )
        .bind(actor_id)
        .bind(completed_after)
        .bind(limit)
        .bind(MISSING_GUEST_NAME)
        .bind(MISSING_HOST_NAME)
        .fetch_all(&mut *tx)
        .await
        .map_err(&list)?;
        tx.commit().await.map_err(&list)?;
        Ok(rows
            .into_iter()
            .map(
                |(booking_id, listing_title, role, subject_name, completed_at)| PendingReview {
                    booking_id,
                    listing_title,
                    role: if role == "host" {
                        Role::Host
                    } else {
                        Role::Guest
                    },
                    subject_name,
                    window_closes_at: completed_at + REVIEW_WINDOW,
                },
            )
            .collect())
    }

    async fn publish_due(&self) -> Result<i64, Error> {
        sqlx::query_scalar("SELECT count(*) FROM app.publish_due_reviews()")
            .fetch_one(&self.pool)
            .await
            .map_err(failed("publish reviews"))
    }
}

#[async_trait]
impl SummaryStore for PostgresReviewStore {
    async fn summary_state(
        &self,
        actor_id: Uuid,
        subject: SummarySubject,
        subject_id: Uuid,
    ) -> Result<SummaryState, Error> {
        let read = failed("review summary state");
        let mut tx = match subject {
            SummarySubject::Listing => db::public_tx(&self.pool).await,
            SummarySubject::Guest => db::user_tx(&self.pool, actor_id).await,
        }
        .map_err(&read)?;
        let state = read_summary_state(&mut tx, subject, subject_id).await?;
        tx.commit().await.map_err(&read)?;
        Ok(state)
    }

    async fn save_summary(
        &self,
        actor_id: Uuid,
        subject: SummarySubject,
        subject_id: Uuid,
        summary: &CachedSummary,
    ) -> Result<(), Error> {
        let save = failed("save review summary");
        let query = sqlx::query_scalar::<_, bool>(SAVE_SUMMARY)
            .bind(subject.as_str())
            .bind(subject_id)
            .bind(&summary.fingerprint)
            .bind(i32::try_from(summary.review_count).unwrap_or(i32::MAX))
            .bind(&summary.summary);
        if subject == SummarySubject::Listing {
            query.fetch_one(&self.pool).await.map_err(&save)?;
            return Ok(());
        }
        let mut tx = db::user_tx(&self.pool, actor_id).await.map_err(&save)?;
        query.fetch_one(&mut *tx).await.map_err(&save)?;
        tx.commit().await.map_err(&save)
    }
}
