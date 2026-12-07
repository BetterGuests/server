use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::postgres::PgRow;
use sqlx::{AssertSqlSafe, PgConnection, PgPool, Row};
use uuid::Uuid;

use super::{Decision, Error, Reason, Report, Status, Store, Submission, Target};
use crate::db;
use crate::stays::STARTED_STAY_CONDITION;

const UNIQUE_VIOLATION: &str = "23505";

const STARTED_STAY_BETWEEN: &str = "SELECT EXISTS (
	SELECT 1 FROM app.bookings b JOIN app.listings l ON l.id = b.listing_id
	WHERE l.host_id = $1 AND b.guest_id = $2 AND ($3::uuid IS NULL OR b.id = $3)
	  AND ";

const FROM_PUBLISHED_LISTING: &str = "SELECT l.id, l.title, l.host_id, l.host_name
		FROM app.listings l
		WHERE l.id = $1 AND l.status = 'published' AND $2::uuid IS NOT NULL";
const HOST_FROM_BOOKING: &str = "SELECT l.id, l.title, l.host_id, l.host_name
		FROM app.bookings b JOIN app.listings l ON l.id = b.listing_id
		WHERE b.id = $1 AND b.guest_id = $2";
const HOST_FROM_CONVERSATION: &str = "SELECT c.listing_id, l.title, c.host_id, l.host_name
		FROM app.conversations c LEFT JOIN app.listings l ON l.id = c.listing_id
		WHERE c.id = $1 AND c.guest_id = $2";
const GUEST_FROM_BOOKING: &str = "SELECT l.id, l.title, b.guest_id, n.display_name
		FROM app.bookings b
		JOIN app.listings l ON l.id = b.listing_id
		LEFT JOIN app.account_names n ON n.account_id = b.guest_id
		WHERE b.id = $1 AND l.host_id = $2";
const GUEST_FROM_CONVERSATION: &str = "SELECT c.listing_id, l.title, c.guest_id, n.display_name
		FROM app.conversations c
		LEFT JOIN app.listings l ON l.id = c.listing_id
		LEFT JOIN app.account_names n ON n.account_id = c.guest_id
		WHERE c.id = $1 AND c.host_id = $2";

struct Subject {
    listing_id: Uuid,
    listing_title: String,
    account_id: Uuid,
    name: String,
}

pub struct PostgresReportStore {
    pool: PgPool,
}

impl PostgresReportStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    async fn select(
        &self,
        admin_id: Uuid,
        open: bool,
        limit: i64,
    ) -> Result<Vec<Report>, sqlx::Error> {
        let mut tx = db::user_tx(&self.pool, admin_id).await?;
        let rows = sqlx::query(
            "SELECT r.id, r.target, r.reason, r.details, r.status, r.reporter_id, r.reporter_name,
			        r.subject_id, r.subject_name,
			        (SELECT count(*)::integer FROM app.user_reports other WHERE other.subject_id = r.subject_id),
			        r.listing_id, r.listing_title, r.booking_id, r.conversation_id IS NOT NULL,
			        COALESCE(r.resolution_note, ''), r.created_at, r.resolved_at
			 FROM app.user_reports r
			 WHERE (r.status = 'open') = $1 AND r.subject_id <> $2
			 ORDER BY CASE WHEN $1 THEN r.created_at END ASC, r.resolved_at DESC, r.id
			 LIMIT $3",
        )
        .bind(open)
        .bind(admin_id)
        .bind(limit)
        .fetch_all(&mut *tx)
        .await?;
        let found = rows.iter().map(report_from).collect::<Result<_, _>>()?;
        tx.commit().await?;
        Ok(found)
    }
}

fn failed(context: &'static str) -> impl Fn(sqlx::Error) -> Error {
    move |error| Error::Database(context.to_owned(), error)
}

fn report_from(row: &PgRow) -> Result<Report, sqlx::Error> {
    Ok(Report {
        id: row.try_get(0)?,
        target: Target::from(row.try_get::<String, _>(1)?),
        reason: Reason::from(row.try_get::<String, _>(2)?),
        details: row.try_get(3)?,
        status: Status::from(row.try_get::<String, _>(4)?),
        reporter_id: row.try_get(5)?,
        reporter_name: row.try_get(6)?,
        subject_id: row.try_get(7)?,
        subject_name: row.try_get(8)?,
        subject_reports: row.try_get(9)?,
        listing_id: row.try_get(10)?,
        listing_title: row.try_get(11)?,
        booking_id: row.try_get(12)?,
        from_conversation: row.try_get(13)?,
        note: row.try_get(14)?,
        created_at: row.try_get(15)?,
        resolved_at: row.try_get(16)?,
    })
}

fn subject_query(submission: &Submission) -> (&'static str, Uuid, &'static str) {
    let from_booking = !submission.booking_id.is_nil();
    if submission.target == Target::GUEST {
        if from_booking {
            (GUEST_FROM_BOOKING, submission.booking_id, "Guest")
        } else {
            (GUEST_FROM_CONVERSATION, submission.conversation_id, "Guest")
        }
    } else if from_booking {
        (HOST_FROM_BOOKING, submission.booking_id, "Host")
    } else if !submission.conversation_id.is_nil() {
        (HOST_FROM_CONVERSATION, submission.conversation_id, "Host")
    } else {
        (FROM_PUBLISHED_LISTING, submission.listing_id, "Host")
    }
}

fn subject_from(row: &PgRow, fallback_name: &str) -> Result<Subject, sqlx::Error> {
    let title: Option<String> = row.try_get(1)?;
    let name: Option<String> = row.try_get(3)?;
    Ok(Subject {
        listing_id: row.try_get(0)?,
        listing_title: title.unwrap_or_default(),
        account_id: row.try_get(2)?,
        name: name
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| fallback_name.to_owned()),
    })
}

async fn find_subject(
    connection: &mut PgConnection,
    reporter_id: Uuid,
    submission: &Submission,
) -> Result<Subject, Error> {
    let (query, context_id, fallback_name) = subject_query(submission);
    let row = sqlx::query(query)
        .bind(context_id)
        .bind(reporter_id)
        .fetch_optional(connection)
        .await
        .map_err(failed("find reported subject"))?
        .ok_or(Error::TargetNotFound)?;
    subject_from(&row, fallback_name).map_err(failed("find reported subject"))
}

fn optional_id(id: Uuid) -> Option<Uuid> {
    (!id.is_nil()).then_some(id)
}

async fn require_started_stay(
    connection: &mut PgConnection,
    host_id: Uuid,
    guest_id: Uuid,
    booking_id: Uuid,
    at: DateTime<Utc>,
) -> Result<(), Error> {
    let query = format!("{STARTED_STAY_BETWEEN}{STARTED_STAY_CONDITION}$4)");
    let started: bool = sqlx::query_scalar(AssertSqlSafe(query))
        .bind(host_id)
        .bind(guest_id)
        .bind(optional_id(booking_id))
        .bind(at)
        .fetch_one(connection)
        .await
        .map_err(failed("check for a started stay"))?;
    if started {
        Ok(())
    } else {
        Err(Error::StayNotStarted)
    }
}

#[async_trait]
impl Store for PostgresReportStore {
    async fn create(
        &self,
        reporter_id: Uuid,
        report_id: Uuid,
        submission: &Submission,
        at: DateTime<Utc>,
    ) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, reporter_id).await?;
        let reported = find_subject(&mut tx, reporter_id, submission).await?;
        if reported.account_id == reporter_id {
            return Err(Error::OwnReport);
        }
        if submission.reason == Reason::PROPERTY_DAMAGE {
            require_started_stay(
                &mut tx,
                reporter_id,
                reported.account_id,
                submission.booking_id,
                at,
            )
            .await?;
        }
        sqlx::query("INSERT INTO app.accounts (id) VALUES ($1) ON CONFLICT (id) DO NOTHING")
            .bind(reporter_id)
            .execute(&mut *tx)
            .await
            .map_err(failed("ensure account"))?;
        let inserted = sqlx::query(
            "INSERT INTO app.user_reports
			   (id, reporter_id, subject_id, target, listing_id, booking_id, conversation_id,
			    listing_title, reporter_name, subject_name, reason, details, created_at)
			 VALUES ($1, $2, $3, $4, $5, $6, $7, left($8, 200),
			   left(COALESCE((SELECT NULLIF(n.display_name, '') FROM app.account_names n WHERE n.account_id = $2), 'Member'), 200),
			   left($9, 200), $10, $11, $12)",
        )
        .bind(report_id)
        .bind(reporter_id)
        .bind(reported.account_id)
        .bind(submission.target.as_str())
        .bind(reported.listing_id)
        .bind(optional_id(submission.booking_id))
        .bind(optional_id(submission.conversation_id))
        .bind(&reported.listing_title)
        .bind(&reported.name)
        .bind(submission.reason.as_str())
        .bind(&submission.details)
        .bind(at)
        .execute(&mut *tx)
        .await;
        if let Err(error) = inserted {
            if db::error_code(&error).as_deref() == Some(UNIQUE_VIOLATION) {
                return Err(Error::AlreadyReported);
            }
            return Err(failed("insert report")(error));
        }
        tx.commit().await?;
        Ok(())
    }

    async fn list(&self, admin_id: Uuid, open: bool, limit: i64) -> Result<Vec<Report>, Error> {
        self.select(admin_id, open, limit)
            .await
            .map_err(failed("select reports"))
    }

    async fn resolve(
        &self,
        admin_id: Uuid,
        report_id: Uuid,
        decision: &Decision,
        at: DateTime<Utc>,
    ) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, admin_id).await?;
        sqlx::query("INSERT INTO app.accounts (id) VALUES ($1) ON CONFLICT (id) DO NOTHING")
            .bind(admin_id)
            .execute(&mut *tx)
            .await
            .map_err(failed("ensure account"))?;
        let updated = sqlx::query(
            "UPDATE app.user_reports
			 SET status = $2, resolution_note = NULLIF($3, ''), resolved_by = $4, resolved_at = $5
			 WHERE id = $1 AND status = 'open'",
        )
        .bind(report_id)
        .bind(decision.outcome.as_str())
        .bind(&decision.note)
        .bind(admin_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(failed("update report"))?;
        if updated.rows_affected() == 0 {
            return Err(Error::ReportNotFound);
        }
        tx.commit().await?;
        Ok(())
    }
}
