use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use sqlx::postgres::PgRow;
use sqlx::{AssertSqlSafe, PgConnection, PgPool, Row};
use uuid::Uuid;

use super::{
    Booking, BookingStore, Detail, DetailStore, Error, ListingRules, MAX_OPEN_REQUESTS,
    PaymentState, Role, Status,
};
use crate::db;
use crate::guest_payments::{self, PaymentStatus};

const EXCLUSION_VIOLATION_CODE: &str = "23P01";
const RESTRICT_VIOLATION_CODE: &str = "23001";
const TRIP_OVERLAP_SQLSTATE: &str = "BG001";
const NOT_RESERVED_SQLSTATE: &str = "BG002";

const MAX_LISTED_BOOKINGS: i64 = 100;

const DETAIL_COLUMNS: &str = "b.id, b.listing_id, b.guest_id, l.host_id, b.status, b.starts_on, b.ends_on,
	b.completed_at, b.decided_at, b.verification_id, b.created_at,
	COALESCE(gn.display_name, ''), COALESCE(gn.avatar_url, ''), l.title, COALESCE(l.city, ''), COALESCE(l.region, ''),
	COALESCE(l.host_name, ''), COALESCE(l.host_avatar_url, ''),
	(b.ends_on - b.starts_on), COALESCE(b.nightly_price_cents, l.nightly_price_cents, 0), l.currency,
	EXISTS (SELECT 1 FROM app.listing_suspensions s WHERE s.listing_id = b.listing_id AND s.lifted_at IS NULL),
	l.time_zone, COALESCE(b.decline_reason, ''),
	COALESCE(b.stay_cents, (b.ends_on - b.starts_on) * COALESCE(b.nightly_price_cents, l.nightly_price_cents, 0)),
	COALESCE(b.verification_level, ''), b.discount_percent, b.discount_cents, b.pays_here, b.requested_at,
	p.status, p.full_refund_due_at IS NOT NULL, COALESCE(c.cancelled_by = 'payment_failed', false)";

const DETAIL_FROM: &str = "FROM app.bookings b
	JOIN app.listings l ON l.id = b.listing_id
	LEFT JOIN app.account_names gn ON gn.account_id = b.guest_id
	LEFT JOIN app.guest_payments p ON p.booking_id = b.id
	LEFT JOIN app.booking_cancellations c ON c.booking_id = b.id";

#[derive(Clone)]
pub struct PostgresBookingStore {
    pool: PgPool,
}

impl PostgresBookingStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    async fn list(
        &self,
        actor_id: Uuid,
        clause: &'static str,
        dates: Option<(NaiveDate, NaiveDate)>,
    ) -> Result<Vec<Detail>, Error> {
        self.select_list(actor_id, clause, dates)
            .await
            .map_err(|error| Error::Database("list bookings", error))
    }

    async fn select_list(
        &self,
        actor_id: Uuid,
        clause: &'static str,
        dates: Option<(NaiveDate, NaiveDate)>,
    ) -> Result<Vec<Detail>, sqlx::Error> {
        let mut tx = db::user_tx(&self.pool, actor_id).await?;
        let statement = AssertSqlSafe(format!("SELECT {DETAIL_COLUMNS} {DETAIL_FROM} {clause}"));
        let mut query = sqlx::query(statement)
            .bind(actor_id)
            .bind(MAX_LISTED_BOOKINGS);
        if let Some((starts_on, ends_on)) = dates {
            query = query.bind(starts_on).bind(ends_on);
        }
        let rows = query.fetch_all(&mut *tx).await?;
        let details = rows
            .iter()
            .map(|row| scan_detail(row).map(|detail| with_role(detail, actor_id)))
            .collect::<Result<Vec<_>, _>>()?;
        tx.commit().await?;
        Ok(details)
    }

    async fn select_one(
        &self,
        actor_id: Uuid,
        booking_id: Uuid,
    ) -> Result<Option<Detail>, sqlx::Error> {
        let mut tx = db::user_tx(&self.pool, actor_id).await?;
        let statement = AssertSqlSafe(format!(
            "SELECT {DETAIL_COLUMNS} {DETAIL_FROM} WHERE b.id = $1"
        ));
        let detail = sqlx::query(statement)
            .bind(booking_id)
            .fetch_optional(&mut *tx)
            .await?
            .map(|row| scan_detail(&row))
            .transpose()?;
        tx.commit().await?;
        Ok(detail)
    }
}

#[async_trait]
impl BookingStore for PostgresBookingStore {
    async fn listing_rules(
        &self,
        acting_user_id: Uuid,
        listing_id: Uuid,
        arrival: NaiveDate,
    ) -> Result<ListingRules, Error> {
        let failed = |error| Error::Database("select listing rules", error);
        let mut tx = db::user_tx(&self.pool, acting_user_id)
            .await
            .map_err(failed)?;
        let row = sqlx::query(
            "
			SELECT l.time_zone,
			       COALESCE((SELECT r.minimum_nights FROM app.listing_night_rates r WHERE r.listing_id = l.id AND r.night = $2), l.minimum_nights),
			       (SELECT count(*) FROM app.bookings b
			        WHERE b.guest_id = app.current_user_id() AND b.status IN ('awaiting_payment', 'requested')
			       ),
			       app.host_billing_on_hold(l.host_id)
			FROM app.listings l WHERE l.id = $1",
        )
        .bind(listing_id)
        .bind(arrival)
        .fetch_optional(&mut *tx)
        .await
        .map_err(failed)?
        .ok_or(Error::ListingPaused)?;
        let rules = ListingRules {
            time_zone: row.try_get(0).map_err(failed)?,
            minimum_nights: row.try_get::<i32, _>(1).map_err(failed)?.into(),
            open_requests: row.try_get(2).map_err(failed)?,
            host_billing_hold: row.try_get(3).map_err(failed)?,
        };
        tx.commit().await.map_err(failed)?;
        Ok(rules)
    }

    async fn create(&self, acting_user_id: Uuid, booking: &Booking) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, acting_user_id)
            .await
            .map_err(|error| Error::Database("begin transaction", error))?;
        sqlx::query("INSERT INTO app.accounts (id) VALUES ($1) ON CONFLICT (id) DO NOTHING")
            .bind(booking.guest_id)
            .execute(&mut *tx)
            .await
            .map_err(|error| Error::Database("ensure guest account", error))?;

        let own: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM app.listings WHERE id = $1 AND host_id = $2)",
        )
        .bind(booking.listing_id)
        .bind(booking.guest_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|error| Error::Database("check listing owner", error))?;
        if own {
            return Err(Error::OwnListing);
        }

        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::uuid::text, 0))")
            .bind(booking.guest_id)
            .execute(&mut *tx)
            .await
            .map_err(|error| Error::Database("lock guest requests", error))?;
        let open_requests: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.bookings WHERE guest_id = $1 AND status IN ('awaiting_payment', 'requested')",
        )
        .bind(booking.guest_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|error| Error::Database("count open requests", error))?;
        if open_requests >= MAX_OPEN_REQUESTS {
            return Err(Error::TooManyOpenRequests);
        }

        let total_cents: i32 = sqlx::query_scalar(
            "INSERT INTO app.bookings (id, listing_id, guest_id, status, starts_on, ends_on, created_at, verification_id, verification_level, discount_percent, pays_here)
			 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, NULLIF($9, ''), $10, $11)
			 RETURNING COALESCE(stay_cents, 0)",
        )
        .bind(booking.id)
        .bind(booking.listing_id)
        .bind(booking.guest_id)
        .bind(booking.status.as_str())
        .bind(booking.starts_on)
        .bind(booking.ends_on)
        .bind(booking.created_at)
        .bind(booking.verification_id)
        .bind(&booking.verification_level)
        .bind(booking.discount_percent)
        .bind(booking.pays_here)
        .fetch_one(&mut *tx)
        .await
        .map_err(|error| match db::error_code(&error).as_deref() {
            Some(EXCLUSION_VIOLATION_CODE) => Error::BookingOverlaps,
            Some(TRIP_OVERLAP_SQLSTATE) => Error::TripOverlaps,
            Some(RESTRICT_VIOLATION_CODE) => Error::ListingPaused,
            _ => Error::Database("insert booking", error),
        })?;
        let total_cents = i64::from(total_cents);
        if booking
            .expected_total_cents
            .is_some_and(|expected| expected != total_cents)
        {
            return Err(Error::PriceChanged { total_cents });
        }
        if booking.pays_here {
            start_payment(&mut tx, booking.id, total_cents).await?;
        }
        tx.commit()
            .await
            .map_err(|error| Error::Database("commit transaction", error))
    }
}

#[async_trait]
impl DetailStore for PostgresBookingStore {
    async fn get(&self, actor_id: Uuid, booking_id: Uuid) -> Result<Detail, Error> {
        let detail = self
            .select_one(actor_id, booking_id)
            .await
            .map_err(|error| Error::Database("select booking", error))?
            .ok_or(Error::BookingNotFound)?;
        Ok(with_role(detail, actor_id))
    }

    async fn list_for_guest(&self, guest_id: Uuid) -> Result<Vec<Detail>, Error> {
        self.list(
            guest_id,
            "WHERE b.guest_id = $1 ORDER BY b.starts_on DESC, b.created_at DESC LIMIT $2",
            None,
        )
        .await
    }

    async fn list_overlapping(
        &self,
        guest_id: Uuid,
        starts_on: NaiveDate,
        ends_on: NaiveDate,
    ) -> Result<Vec<Detail>, Error> {
        self.list(
            guest_id,
            "WHERE b.guest_id = $1 AND b.status IN ('awaiting_payment', 'requested', 'confirmed') AND daterange(b.starts_on, b.ends_on, '[)') && daterange($3, $4, '[)') ORDER BY b.starts_on, b.created_at LIMIT $2",
            Some((starts_on, ends_on)),
        )
        .await
    }

    async fn list_for_host(&self, host_id: Uuid) -> Result<Vec<Detail>, Error> {
        self.list(
            host_id,
            "WHERE l.host_id = $1 AND b.ends_on >= CURRENT_DATE - 31 AND b.status IN ('confirmed', 'completed') ORDER BY b.starts_on ASC, b.created_at ASC LIMIT $2",
            None,
        )
        .await
    }

    async fn list_requests_for_host(&self, host_id: Uuid) -> Result<Vec<Detail>, Error> {
        self.list(
            host_id,
            "WHERE l.host_id = $1 AND b.status = 'requested' ORDER BY COALESCE(b.requested_at, b.created_at) ASC LIMIT $2",
            None,
        )
        .await
    }

    async fn decide(
        &self,
        host_id: Uuid,
        booking_id: Uuid,
        next: Status,
        reason: &str,
        decided_at: DateTime<Utc>,
    ) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, host_id)
            .await
            .map_err(|error| Error::Database("begin transaction", error))?;
        let updated = sqlx::query(
            "UPDATE app.bookings b
			 SET status = $3, decided_at = $4, decline_reason = NULLIF($5, '')
			 FROM app.listings l
			 WHERE b.id = $1 AND l.id = b.listing_id AND l.host_id = $2 AND b.status = 'requested'
			   AND ($3 <> 'confirmed' OR NOT b.pays_here OR app.paid_place_host(l.id) IS NOT NULL)",
        )
        .bind(booking_id)
        .bind(host_id)
        .bind(next.as_str())
        .bind(decided_at)
        .bind(reason)
        .execute(&mut *tx)
        .await
        .map_err(|error| match db::error_code(&error).as_deref() {
            Some(RESTRICT_VIOLATION_CODE) => Error::ListingPaused,
            Some(EXCLUSION_VIOLATION_CODE) => Error::BookingOverlaps,
            Some(NOT_RESERVED_SQLSTATE) => Error::BookingSystemUnavailable,
            _ => Error::Database("decide booking", error),
        })?;
        if updated.rows_affected() != 1 {
            let still_requested: Option<bool> = sqlx::query_scalar(
                "SELECT b.status = 'requested'
				 FROM app.bookings b JOIN app.listings l ON l.id = b.listing_id
				 WHERE b.id = $1 AND l.host_id = $2",
            )
            .bind(booking_id)
            .bind(host_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|error| Error::Database("look up booking", error))?;
            return Err(match still_requested {
                None => Error::BookingNotFound,
                Some(true) => Error::PaymentsPaused,
                Some(false) => Error::NotAwaitingApproval,
            });
        }
        tx.commit()
            .await
            .map_err(|error| Error::Database("commit transaction", error))
    }

    async fn cancel_by_guest(&self, guest_id: Uuid, booking_id: Uuid) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, guest_id)
            .await
            .map_err(|error| Error::Database("begin transaction", error))?;
        let updated = sqlx::query(
            "UPDATE app.bookings SET status = 'cancelled'
			 WHERE id = $1 AND guest_id = $2 AND status = 'requested'",
        )
        .bind(booking_id)
        .bind(guest_id)
        .execute(&mut *tx)
        .await
        .map_err(|error| Error::Database("cancel booking", error))?;
        if updated.rows_affected() != 1 {
            return Err(missing_or_conflict(
                &mut tx,
                Error::NotCancellable,
                "SELECT EXISTS (SELECT 1 FROM app.bookings WHERE id = $1 AND guest_id = $2)",
                booking_id,
                guest_id,
            )
            .await);
        }
        tx.commit()
            .await
            .map_err(|error| Error::Database("commit transaction", error))
    }
}

async fn start_payment(
    connection: &mut PgConnection,
    booking_id: Uuid,
    total_cents: i64,
) -> Result<(), Error> {
    let starting = |error| Error::Database("start the guest payment", error);
    let fee_cents = i32::try_from(guest_payments::fee_on(total_cents))
        .map_err(|error| starting(sqlx::Error::Encode(error.into())))?;
    sqlx::query("SELECT app.start_guest_payment($1, $2, $1)")
        .bind(booking_id)
        .bind(fee_cents)
        .execute(connection)
        .await
        .map_err(starting)?;
    Ok(())
}

fn payment_state(
    status: Status,
    payment: PaymentStatus,
    refund_due: bool,
    charge_failed: bool,
    was_requested: bool,
) -> PaymentState {
    if refund_due {
        return PaymentState::RefundDue;
    }
    if charge_failed {
        return PaymentState::Failed;
    }
    let over = matches!(status, Status::Cancelled | Status::Declined);
    match payment {
        PaymentStatus::Paid => PaymentState::Paid,
        PaymentStatus::Failed => PaymentState::Failed,
        PaymentStatus::Released if was_requested => PaymentState::HoldReleased,
        PaymentStatus::Released => PaymentState::NotFinished,
        _ if over => PaymentState::ReleasingHold,
        PaymentStatus::AwaitingCard => PaymentState::FinishPaying,
        PaymentStatus::Held if status == Status::Requested => PaymentState::CardHeld,
        PaymentStatus::Held | PaymentStatus::Capturing => PaymentState::Charging,
        PaymentStatus::Releasing => PaymentState::ReleasingHold,
    }
}

async fn missing_or_conflict(
    connection: &mut PgConnection,
    conflict: Error,
    owns_query: &'static str,
    booking_id: Uuid,
    actor_id: Uuid,
) -> Error {
    let owns: Result<bool, sqlx::Error> = sqlx::query_scalar(owns_query)
        .bind(booking_id)
        .bind(actor_id)
        .fetch_one(connection)
        .await;
    match owns {
        Err(error) => Error::Database("look up booking", error),
        Ok(false) => Error::BookingNotFound,
        Ok(true) => conflict,
    }
}

fn scan_detail(row: &PgRow) -> Result<Detail, sqlx::Error> {
    let status: String = row.try_get(4)?;
    let status = Status::parse(&status)
        .ok_or_else(|| sqlx::Error::Decode(format!("unknown booking status {status:?}").into()))?;
    let verification_id: Option<Uuid> = row.try_get(9)?;
    let stay_cents = i64::from(row.try_get::<i32, _>(24)?);
    let discount_cents = i64::from(row.try_get::<i32, _>(27)?);
    let requested_at: Option<DateTime<Utc>> = row.try_get(29)?;
    let payment = row
        .try_get::<Option<String>, _>(30)?
        .map(|payment| {
            let payment = PaymentStatus::parse(&payment).ok_or_else(|| {
                sqlx::Error::Decode(format!("unknown payment status {payment:?}").into())
            })?;
            Ok::<_, sqlx::Error>(payment_state(
                status,
                payment,
                row.try_get(31)?,
                row.try_get(32)?,
                requested_at.is_some(),
            ))
        })
        .transpose()?;
    Ok(Detail {
        booking: Booking {
            id: row.try_get(0)?,
            listing_id: row.try_get(1)?,
            guest_id: row.try_get(2)?,
            status,
            starts_on: row.try_get(5)?,
            ends_on: row.try_get(6)?,
            completed_at: row.try_get(7)?,
            decided_at: row.try_get(8)?,
            verification_id,
            created_at: row.try_get(10)?,
            verification_level: row.try_get(25)?,
            discount_percent: row.try_get::<i32, _>(26)?.into(),
            expected_total_cents: None,
            pays_here: row.try_get(28)?,
            requested_at,
            checkout_url: String::new(),
        },
        host_id: row.try_get(3)?,
        role: Role::Guest,
        guest_name: row.try_get(11)?,
        guest_avatar_url: row.try_get(12)?,
        guest_verified: verification_id.is_some(),
        listing_title: row.try_get(13)?,
        listing_city: row.try_get(14)?,
        listing_region: row.try_get(15)?,
        host_name: row.try_get(16)?,
        host_avatar_url: row.try_get(17)?,
        nights: row.try_get::<i32, _>(18)?.into(),
        nightly_price_cents: row.try_get::<i32, _>(19)?.into(),
        stay_cents,
        discount_cents,
        stay_before_discount_cents: stay_cents + discount_cents,
        guest_tier: String::new(),
        total_cents: stay_cents,
        currency: row.try_get(20)?,
        listing_paused: row.try_get(21)?,
        listing_time_zone: row.try_get(22)?,
        decline_reason: row.try_get(23)?,
        payment,
    })
}

fn with_role(mut detail: Detail, actor_id: Uuid) -> Detail {
    detail.role = if detail.host_id == actor_id {
        Role::Host
    } else {
        Role::Guest
    };
    detail
}
