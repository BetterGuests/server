use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::{
    AdminListing, Booking, Cancellation, CancelledBy, Decision, Error, ExpiredRequest,
    HOST_CANCELLATION_LIMIT, PopularListing, Report, ReportStatus, STATUS_CONFIRMED,
    STATUS_REQUESTED, SUSPENSION_REASON, Store, TeamReport,
};
use crate::db::{self, Tx};

const UNIQUE_VIOLATION: &str = "23505";
const RESTRICT_VIOLATION: &str = "23001";

macro_rules! report_columns {
    () => {
        "booking_id, guest_id, host_id, listing_title, details,
		status, COALESCE(resolution_note, ''), created_at"
    };
}

const SELECT_REPORT: &str = concat!(
    "SELECT ",
    report_columns!(),
    " FROM app.stay_reports WHERE booking_id = $1"
);

const RESOLVE_REPORT: &str = concat!(
    "UPDATE app.stay_reports
			 SET status = 'resolved', resolution_note = NULLIF($2, ''), resolved_by = $3, resolved_at = $4
			 WHERE booking_id = $1 AND status = 'open'
			 RETURNING ",
    report_columns!()
);

pub struct PostgresCancellationStore {
    pool: PgPool,
}

impl PostgresCancellationStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

fn unknown_value(column: &str, value: &str) -> sqlx::Error {
    sqlx::Error::Decode(format!("unknown {column} {value:?}").into())
}

fn report_from(row: &PgRow) -> Result<Report, sqlx::Error> {
    let status: String = row.try_get(5)?;
    Ok(Report {
        booking_id: row.try_get(0)?,
        guest_id: row.try_get(1)?,
        host_id: row.try_get(2)?,
        listing_title: row.try_get(3)?,
        details: row.try_get(4)?,
        status: ReportStatus::parse(&status).ok_or_else(|| unknown_value("status", &status))?,
        note: row.try_get(6)?,
        created_at: row.try_get(7)?,
    })
}

async fn load_booking(
    tx: &mut Tx,
    actor_id: Uuid,
    booking_id: Uuid,
) -> Result<Option<Booking>, Error> {
    let Some(row) = sqlx::query(
        "SELECT b.id, b.listing_id, l.title, b.guest_id, l.host_id, b.status, b.starts_on,
			        to_char(l.check_in_time, 'HH24:MI'), l.time_zone, b.decided_at
			 FROM app.bookings b
			 JOIN app.listings l ON l.id = b.listing_id
			 WHERE b.id = $1 AND (b.guest_id = $2 OR l.host_id = $2)",
    )
    .bind(booking_id)
    .bind(actor_id)
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Ok(None);
    };
    let mut booking = Booking {
        booking_id: row.try_get(0)?,
        listing_id: row.try_get(1)?,
        listing_title: row.try_get(2)?,
        guest_id: row.try_get(3)?,
        host_id: row.try_get(4)?,
        status: row.try_get(5)?,
        starts_on: row.try_get(6)?,
        check_in_time: row.try_get(7)?,
        time_zone: row.try_get(8)?,
        approved_at: row.try_get(9)?,
        cancellation: None,
        report: None,
    };
    let selecting_cancellation = |error| Error::Database("select cancellation", error);
    let cancelled_by: Option<String> = sqlx::query_scalar(
        "SELECT cancelled_by FROM app.booking_cancellations WHERE booking_id = $1",
    )
    .bind(booking_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(selecting_cancellation)?;
    if let Some(value) = cancelled_by {
        booking.cancellation = Some(Cancellation {
            booking_id: Uuid::nil(),
            guest_id: Uuid::nil(),
            host_id: Uuid::nil(),
            listing_id: Uuid::nil(),
            cancelled_by: CancelledBy::parse(&value)
                .ok_or_else(|| selecting_cancellation(unknown_value("cancelled_by", &value)))?,
        });
    }
    let selecting_report = |error| Error::Database("select report", error);
    booking.report = sqlx::query(SELECT_REPORT)
        .bind(booking_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(selecting_report)?
        .map(|row| report_from(&row))
        .transpose()
        .map_err(selecting_report)?;
    Ok(Some(booking))
}

async fn insert_cancellation(tx: &mut Tx, cancellation: Cancellation) -> Result<(), Error> {
    sqlx::query(
        "INSERT INTO app.booking_cancellations
		     (booking_id, guest_id, host_id, listing_id, cancelled_by, amount_cents, refund_cents, refund_status)
		 VALUES ($1, $2, $3, $4, $5, 0, 0, 'none')",
    )
    .bind(cancellation.booking_id)
    .bind(cancellation.guest_id)
    .bind(cancellation.host_id)
    .bind(cancellation.listing_id)
    .bind(cancellation.cancelled_by.as_str())
    .execute(&mut **tx)
    .await
    .map_err(|error| unique_as(error, Error::NotCancellable, "insert cancellation"))?;
    Ok(())
}

async fn mark_cancelled(tx: &mut Tx, booking_id: Uuid, from: &str) -> Result<(), Error> {
    let done =
        sqlx::query("UPDATE app.bookings SET status = 'cancelled' WHERE id = $1 AND status = $2")
            .bind(booking_id)
            .bind(from)
            .execute(&mut **tx)
            .await
            .map_err(|error| Error::Database("cancel booking", error))?;
    if done.rows_affected() != 1 {
        return Err(Error::NotCancellable);
    }
    Ok(())
}

fn unique_as(error: sqlx::Error, conflict: Error, operation: &'static str) -> Error {
    if db::error_code(&error).as_deref() == Some(UNIQUE_VIOLATION) {
        conflict
    } else {
        Error::Database(operation, error)
    }
}

async fn ensure_account(tx: &mut Tx, account_id: Uuid) -> Result<(), Error> {
    sqlx::query("INSERT INTO app.accounts (id) VALUES ($1) ON CONFLICT (id) DO NOTHING")
        .bind(account_id)
        .execute(&mut **tx)
        .await
        .map_err(|error| Error::Database("ensure account", error))?;
    Ok(())
}

impl PostgresCancellationStore {
    async fn admin_check(&self, account_id: Uuid) -> Result<bool, sqlx::Error> {
        let mut tx = db::user_tx(&self.pool, account_id).await?;
        let admin = sqlx::query_scalar("SELECT app.is_admin()")
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(admin)
    }

    async fn team_report_rows(
        &self,
        admin_id: Uuid,
        status: ReportStatus,
        limit: i64,
    ) -> Result<Vec<TeamReport>, sqlx::Error> {
        let mut tx = db::user_tx(&self.pool, admin_id).await?;
        let rows = sqlx::query(
            "SELECT r.booking_id, r.guest_id, r.host_id, r.listing_title, r.details,
			        r.status, COALESCE(r.resolution_note, ''), r.created_at,
			        COALESCE(NULLIF(guest.display_name, ''), 'Guest'),
			        COALESCE(NULLIF(l.host_name, ''), NULLIF(host.display_name, ''), 'Host'),
			        r.guest_id <> $2 AND r.host_id <> $2, r.resolved_at
			 FROM app.stay_reports r
			 LEFT JOIN app.bookings b ON b.id = r.booking_id
			 LEFT JOIN app.listings l ON l.id = b.listing_id
			 LEFT JOIN app.account_names guest ON guest.account_id = r.guest_id
			 LEFT JOIN app.account_names host ON host.account_id = r.host_id
			 WHERE r.status = $1
			 ORDER BY CASE WHEN $1 = 'open' THEN r.created_at END ASC, r.resolved_at DESC, r.booking_id
			 LIMIT $3",
        )
        .bind(status.as_str())
        .bind(admin_id)
        .bind(limit)
        .fetch_all(&mut *tx)
        .await?;
        let reports = rows
            .iter()
            .map(|row| {
                Ok(TeamReport {
                    report: report_from(row)?,
                    guest_name: row.try_get(8)?,
                    host_name: row.try_get(9)?,
                    can_decide: row.try_get(10)?,
                    resolved_at: row.try_get(11)?,
                })
            })
            .collect::<Result<Vec<_>, sqlx::Error>>()?;
        tx.commit().await?;
        Ok(reports)
    }

    async fn suspended_row(
        &self,
        admin_id: Uuid,
        booking_id: Uuid,
    ) -> Result<Option<Booking>, sqlx::Error> {
        let mut tx = db::user_tx(&self.pool, admin_id).await?;
        let row = sqlx::query(
            "SELECT b.id, b.listing_id, b.guest_id, l.host_id, b.status, b.starts_on,
			        to_char(l.check_in_time, 'HH24:MI'), l.time_zone
			 FROM app.bookings b
			 JOIN app.listings l ON l.id = b.listing_id
			 WHERE b.id = $1 AND b.status IN ('awaiting_payment', 'requested', 'pending', 'confirmed')
			   AND (app.is_banned(b.guest_id) OR app.is_banned(l.host_id))",
        )
        .bind(booking_id)
        .fetch_optional(&mut *tx)
        .await?;
        let booking = row
            .map(|row| {
                Ok::<_, sqlx::Error>(Booking {
                    booking_id: row.try_get(0)?,
                    listing_id: row.try_get(1)?,
                    listing_title: String::new(),
                    guest_id: row.try_get(2)?,
                    host_id: row.try_get(3)?,
                    status: row.try_get(4)?,
                    starts_on: row.try_get(5)?,
                    check_in_time: row.try_get(6)?,
                    time_zone: row.try_get(7)?,
                    approved_at: None,
                    cancellation: None,
                    report: None,
                })
            })
            .transpose()?;
        tx.commit().await?;
        Ok(booking)
    }

    async fn admin_listing_rows(
        &self,
        admin_id: Uuid,
        cancellations_since: DateTime<Utc>,
        limit: i64,
    ) -> Result<Vec<AdminListing>, sqlx::Error> {
        let mut tx = db::user_tx(&self.pool, admin_id).await?;
        let rows = sqlx::query(
            "SELECT l.id, l.host_id, l.title, COALESCE(l.host_name, ''), COALESCE(l.city, ''), l.status,
			        s.listing_id IS NOT NULL, COALESCE(s.paused_by = 'team', false), COALESCE(s.reason, ''), s.created_at,
			        (SELECT count(*)::integer FROM app.booking_cancellations c
			         WHERE c.listing_id = l.id AND c.cancelled_by = 'host' AND c.created_at > $1),
			        COALESCE((SELECT p.object_key FROM app.listing_photos p
			                  WHERE p.listing_id = l.id AND p.screening = 'passed' ORDER BY p.position LIMIT 1), '')
			 FROM app.listings l
			 LEFT JOIN app.listing_suspensions s ON s.listing_id = l.id AND s.lifted_at IS NULL
			 WHERE l.status = 'published' OR s.listing_id IS NOT NULL
			 ORDER BY (s.listing_id IS NULL), s.created_at DESC, l.title, l.id
			 LIMIT $2",
        )
        .bind(cancellations_since)
        .bind(limit)
        .fetch_all(&mut *tx)
        .await?;
        let listings = rows
            .iter()
            .map(|row| {
                Ok(AdminListing {
                    listing_id: row.try_get(0)?,
                    host_id: row.try_get(1)?,
                    title: row.try_get(2)?,
                    host_name: row.try_get(3)?,
                    city: row.try_get(4)?,
                    status: row.try_get(5)?,
                    paused: row.try_get(6)?,
                    taken_down: row.try_get(7)?,
                    reason: row.try_get(8)?,
                    paused_at: row.try_get(9)?,
                    host_cancellations: i64::from(row.try_get::<i32, _>(10)?),
                    cover_photo_key: row.try_get(11)?,
                    cover_photo_url: String::new(),
                })
            })
            .collect::<Result<Vec<_>, sqlx::Error>>()?;
        tx.commit().await?;
        Ok(listings)
    }

    async fn popular_rows(
        &self,
        admin_id: Uuid,
        booked_since: DateTime<Utc>,
        cities: &[String],
        limit: i64,
    ) -> Result<Vec<PopularListing>, sqlx::Error> {
        let mut tx = db::user_tx(&self.pool, admin_id).await?;
        let rows = sqlx::query(
            "SELECT l.id, l.title, COALESCE(l.host_name, ''), COALESCE(l.city, ''),
			        COALESCE(b.bookings, 0), COALESCE(r.reviews, 0), COALESCE(r.rating, 0),
			        COALESCE((SELECT p.object_key FROM app.listing_photos p
			                  WHERE p.listing_id = l.id AND p.screening = 'passed' ORDER BY p.position LIMIT 1), '')
			 FROM app.listings l
			 LEFT JOIN (
			     SELECT listing_id, count(*)::integer AS bookings
			     FROM app.bookings
			     WHERE status IN ('confirmed', 'completed') AND created_at > $1
			     GROUP BY listing_id
			 ) b ON b.listing_id = l.id
			 LEFT JOIN (
			     SELECT listing_id, count(*)::integer AS reviews, avg(rating)::float8 AS rating
			     FROM app.listing_reviews
			     GROUP BY listing_id
			 ) r ON r.listing_id = l.id
			 WHERE l.status = 'published'
			   AND NOT EXISTS (SELECT 1 FROM app.listing_suspensions s WHERE s.listing_id = l.id AND s.lifted_at IS NULL)
			   AND (cardinality($3::text[]) = 0 OR lower(btrim(COALESCE(l.city, ''))) = ANY($3::text[]))
			 ORDER BY COALESCE(b.bookings, 0) DESC, COALESCE(r.reviews, 0) DESC, COALESCE(r.rating, 0) DESC, l.title, l.id
			 LIMIT $2",
        )
        .bind(booked_since)
        .bind(limit)
        .bind(cities)
        .fetch_all(&mut *tx)
        .await?;
        let listings = rows
            .iter()
            .map(|row| {
                Ok(PopularListing {
                    listing_id: row.try_get(0)?,
                    title: row.try_get(1)?,
                    host_name: row.try_get(2)?,
                    city: row.try_get(3)?,
                    bookings: i64::from(row.try_get::<i32, _>(4)?),
                    reviews: i64::from(row.try_get::<i32, _>(5)?),
                    rating: row.try_get(6)?,
                    cover_photo_key: row.try_get(7)?,
                    cover_photo_url: String::new(),
                })
            })
            .collect::<Result<Vec<_>, sqlx::Error>>()?;
        tx.commit().await?;
        Ok(listings)
    }
}

#[async_trait]
impl Store for PostgresCancellationStore {
    async fn booking(&self, actor_id: Uuid, booking_id: Uuid) -> Result<Booking, Error> {
        let loading = |error| Error::Database("load booking", error);
        let mut tx = db::user_tx(&self.pool, actor_id).await.map_err(loading)?;
        let booking = load_booking(&mut tx, actor_id, booking_id)
            .await
            .map_err(|error| match error {
                Error::Transaction(error) => loading(error),
                other => other,
            })?
            .ok_or(Error::BookingNotFound)?;
        tx.commit().await.map_err(loading)?;
        Ok(booking)
    }

    async fn cancel(
        &self,
        actor_id: Uuid,
        cancellation: Cancellation,
        host_cancellations_since: DateTime<Utc>,
    ) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, actor_id).await?;
        insert_cancellation(&mut tx, cancellation).await?;
        mark_cancelled(&mut tx, cancellation.booking_id, STATUS_CONFIRMED).await?;
        if cancellation.cancelled_by == CancelledBy::Host {
            sqlx::query(
                "INSERT INTO app.listing_suspensions (listing_id, host_id, reason)
				 SELECT $1, $2, $3
				 WHERE (
				     SELECT count(*) FROM app.booking_cancellations c
				     WHERE c.listing_id = $1 AND c.cancelled_by = 'host' AND c.created_at > GREATEST(
				         $4::timestamptz,
				         COALESCE((SELECT s.lifted_at FROM app.listing_suspensions s WHERE s.listing_id = $1 AND s.lifted_by IS NOT NULL), $4::timestamptz))
				 ) >= $5
				 ON CONFLICT (listing_id) DO UPDATE
				 SET reason = EXCLUDED.reason, paused_by = 'host_cancellations', created_at = now(),
				     lifted_at = NULL, lifted_by = NULL
				 WHERE app.listing_suspensions.lifted_at IS NOT NULL OR app.listing_suspensions.paused_by = 'verification'",
            )
            .bind(cancellation.listing_id)
            .bind(cancellation.host_id)
            .bind(SUSPENSION_REASON)
            .bind(host_cancellations_since)
            .bind(HOST_CANCELLATION_LIMIT)
            .execute(&mut *tx)
            .await
            .map_err(|error| Error::Database("pause listing", error))?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn expired_requests(&self, limit: i32) -> Result<Vec<ExpiredRequest>, Error> {
        let querying = |error| Error::Database("query expired requests", error);
        let rows = sqlx::query("SELECT booking_id, guest_id FROM app.expired_booking_requests($1)")
            .bind(limit)
            .fetch_all(&self.pool)
            .await
            .map_err(querying)?;
        rows.iter()
            .map(|row| {
                Ok(ExpiredRequest {
                    booking_id: row.try_get(0)?,
                    guest_id: row.try_get(1)?,
                })
            })
            .collect()
    }

    async fn expire(&self, request: ExpiredRequest) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, request.guest_id).await?;
        let selecting = |error| Error::Database("select expiring booking", error);
        let row = sqlx::query(
            "SELECT b.listing_id, l.host_id FROM app.bookings b JOIN app.listings l ON l.id = b.listing_id
				 WHERE b.id = $1 AND b.guest_id = $2",
        )
        .bind(request.booking_id)
        .bind(request.guest_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(selecting)?;
        let cancellation = Cancellation {
            booking_id: request.booking_id,
            guest_id: request.guest_id,
            listing_id: row.try_get(0).map_err(selecting)?,
            host_id: row.try_get(1).map_err(selecting)?,
            cancelled_by: CancelledBy::Expired,
        };
        insert_cancellation(&mut tx, cancellation).await?;
        mark_cancelled(&mut tx, request.booking_id, STATUS_REQUESTED).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn create_report(&self, report: &Report) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, report.guest_id).await?;
        sqlx::query(
            "INSERT INTO app.stay_reports
			     (booking_id, guest_id, host_id, listing_title, details, amount_cents, status)
			 VALUES ($1, $2, $3, $4, $5, 0, 'open')",
        )
        .bind(report.booking_id)
        .bind(report.guest_id)
        .bind(report.host_id)
        .bind(&report.listing_title)
        .bind(&report.details)
        .execute(&mut *tx)
        .await
        .map_err(|error| unique_as(error, Error::AlreadyReported, "insert report"))?;
        tx.commit().await?;
        Ok(())
    }

    async fn is_admin(&self, account_id: Uuid) -> Result<bool, Error> {
        self.admin_check(account_id)
            .await
            .map_err(|error| Error::Database("check admin", error))
    }

    async fn team_reports(
        &self,
        admin_id: Uuid,
        status: ReportStatus,
        limit: i64,
    ) -> Result<Vec<TeamReport>, Error> {
        self.team_report_rows(admin_id, status, limit)
            .await
            .map_err(|error| Error::Database("list reports", error))
    }

    async fn suspended_booking(&self, admin_id: Uuid, booking_id: Uuid) -> Result<Booking, Error> {
        self.suspended_row(admin_id, booking_id)
            .await
            .map_err(|error| Error::Database("load booking for the team", error))?
            .ok_or(Error::BookingNotFound)
    }

    async fn team_cancel(
        &self,
        admin_id: Uuid,
        cancellation: Cancellation,
        from_status: &str,
    ) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, admin_id).await?;
        insert_cancellation(&mut tx, cancellation).await?;
        mark_cancelled(&mut tx, cancellation.booking_id, from_status).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn resolve(
        &self,
        admin_id: Uuid,
        booking_id: Uuid,
        decision: &Decision,
        at: DateTime<Utc>,
    ) -> Result<Report, Error> {
        let mut tx = db::user_tx(&self.pool, admin_id).await?;
        ensure_account(&mut tx, admin_id).await?;
        let selecting = |error| Error::Database("select report", error);
        let row = sqlx::query(SELECT_REPORT)
            .bind(booking_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(selecting)?
            .ok_or(Error::BookingNotFound)?;
        let current = report_from(&row).map_err(selecting)?;
        if current.guest_id == admin_id || current.host_id == admin_id {
            return Err(Error::PartyToReport);
        }
        if current.status != ReportStatus::Open {
            return Err(Error::AlreadyDecided);
        }
        let resolving = |error| Error::Database("resolve report", error);
        let row = sqlx::query(RESOLVE_REPORT)
            .bind(booking_id)
            .bind(&decision.note)
            .bind(admin_id)
            .bind(at)
            .fetch_optional(&mut *tx)
            .await
            .map_err(resolving)?
            .ok_or(Error::AlreadyDecided)?;
        let report = report_from(&row).map_err(resolving)?;
        tx.commit().await?;
        Ok(report)
    }

    async fn admin_listings(
        &self,
        admin_id: Uuid,
        cancellations_since: DateTime<Utc>,
        limit: i64,
    ) -> Result<Vec<AdminListing>, Error> {
        self.admin_listing_rows(admin_id, cancellations_since, limit)
            .await
            .map_err(|error| Error::Database("list listings for the team", error))
    }

    async fn popular_listings(
        &self,
        admin_id: Uuid,
        booked_since: DateTime<Utc>,
        cities: &[String],
        limit: i64,
    ) -> Result<Vec<PopularListing>, Error> {
        self.popular_rows(admin_id, booked_since, cities, limit)
            .await
            .map_err(|error| Error::Database("list popular listings", error))
    }

    async fn pause_listing(
        &self,
        admin_id: Uuid,
        listing_id: Uuid,
        reason: &str,
    ) -> Result<Uuid, Error> {
        let mut tx = db::user_tx(&self.pool, admin_id).await?;
        let host_id: Uuid = sqlx::query_scalar("SELECT host_id FROM app.listings WHERE id = $1")
            .bind(listing_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|error| Error::Database("select listing", error))?
            .ok_or(Error::ListingNotFound)?;
        let done = sqlx::query(
            "INSERT INTO app.listing_suspensions (listing_id, host_id, reason, paused_by)
			 VALUES ($1, $2, $3, 'team')
			 ON CONFLICT (listing_id) DO UPDATE
			 SET reason = EXCLUDED.reason, paused_by = 'team', created_at = now(), lifted_at = NULL, lifted_by = NULL
			 WHERE app.listing_suspensions.lifted_at IS NOT NULL OR app.listing_suspensions.paused_by <> 'team'",
        )
        .bind(listing_id)
        .bind(host_id)
        .bind(reason)
        .execute(&mut *tx)
        .await
        .map_err(|error| Error::Database("pause listing", error))?;
        if done.rows_affected() == 0 {
            return Err(Error::AlreadyPaused);
        }
        tx.commit().await?;
        Ok(host_id)
    }

    async fn unpause_listing(
        &self,
        admin_id: Uuid,
        listing_id: Uuid,
        at: DateTime<Utc>,
    ) -> Result<Uuid, Error> {
        let mut tx = db::user_tx(&self.pool, admin_id).await?;
        ensure_account(&mut tx, admin_id).await?;
        let host_id = sqlx::query_scalar(
            "UPDATE app.listing_suspensions SET lifted_at = $2, lifted_by = $3
			 WHERE listing_id = $1 AND lifted_at IS NULL
			 RETURNING host_id",
        )
        .bind(listing_id)
        .bind(at)
        .bind(admin_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|error| {
            if db::error_code(&error).as_deref() == Some(RESTRICT_VIOLATION) {
                Error::HostBanned
            } else {
                Error::Database("lift pause", error)
            }
        })?
        .ok_or(Error::NotPaused)?;
        tx.commit().await?;
        Ok(host_id)
    }
}
