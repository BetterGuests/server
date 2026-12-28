use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::{
    Address, ArrivalDetails, ArrivalGuide, Error, GuideInput, GuideStore, Record, Schedule,
    StayStore,
};
use crate::db;

pub const STARTED_STAY_CONDITION: &str = "b.status IN ('confirmed', 'completed') AND (b.starts_on + l.check_in_time) AT TIME ZONE l.time_zone <= ";

pub struct PostgresStayStore {
    pool: PgPool,
}

impl PostgresStayStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    async fn find_stay(
        &self,
        actor_id: Uuid,
        booking_id: Uuid,
    ) -> Result<Option<Record>, sqlx::Error> {
        let mut tx = db::user_tx(&self.pool, actor_id).await?;
        let row = sqlx::query(
            "SELECT b.id, b.listing_id, l.title, b.guest_id, l.host_id, b.status, b.starts_on, b.ends_on, b.decided_at,
                    to_char(l.check_in_time, 'HH24:MI'), to_char(l.check_out_time, 'HH24:MI'), l.time_zone,
                    s.checked_in_at, s.checked_out_at, a.listing_id IS NOT NULL,
                    COALESCE(a.entry_instructions, ''), COALESCE(a.entry_code, ''), COALESCE(a.wifi_name, ''),
                    COALESCE(a.wifi_password, ''), COALESCE(a.checkout_instructions, ''),
                    COALESCE(l.address_line1, ''), COALESCE(l.address_line2, ''), COALESCE(l.city, ''), COALESCE(l.region, ''),
                    COALESCE(l.postal_code, ''), COALESCE(l.country_code, ''),
                    b.pays_here AND NOT EXISTS (
                        SELECT 1 FROM app.guest_payments p WHERE p.booking_id = b.id AND p.status = 'paid'
                    )
             FROM app.bookings b
             JOIN app.listings l ON l.id = b.listing_id
             LEFT JOIN app.booking_stays s ON s.booking_id = b.id
             LEFT JOIN app.listing_arrival_guides a ON a.listing_id = b.listing_id
             WHERE b.id = $1 AND (b.guest_id = $2 OR l.host_id = $2)",
        )
        .bind(booking_id)
        .bind(actor_id)
        .fetch_optional(&mut *tx)
        .await?;
        let record = row.as_ref().map(record_from).transpose()?;
        if record.is_some() {
            tx.commit().await?;
        }
        Ok(record)
    }

    async fn find_guide(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
    ) -> Result<Option<ArrivalGuide>, sqlx::Error> {
        let mut tx = db::user_tx(&self.pool, host_id).await?;
        let row = sqlx::query(
            "SELECT l.title, a.listing_id IS NOT NULL,
                    to_char(l.check_in_time, 'HH24:MI'), to_char(l.check_out_time, 'HH24:MI'), l.time_zone,
                    COALESCE(a.entry_instructions, ''), COALESCE(a.entry_code, ''), COALESCE(a.wifi_name, ''),
                    COALESCE(a.wifi_password, ''), COALESCE(a.checkout_instructions, '')
             FROM app.listings l
             LEFT JOIN app.listing_arrival_guides a ON a.listing_id = l.id
             WHERE l.id = $1 AND l.host_id = $2",
        )
        .bind(listing_id)
        .bind(host_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let guide = ArrivalGuide {
            listing_id,
            listing_title: row.try_get(0)?,
            saved: row.try_get(1)?,
            schedule: schedule_from(&row, 2)?,
            details: details_from(&row, 5)?,
        };
        tx.commit().await?;
        Ok(Some(guide))
    }
}

fn schedule_from(row: &PgRow, first: usize) -> Result<Schedule, sqlx::Error> {
    Ok(Schedule {
        check_in_time: row.try_get(first)?,
        check_out_time: row.try_get(first + 1)?,
        time_zone: row.try_get(first + 2)?,
    })
}

fn details_from(row: &PgRow, first: usize) -> Result<ArrivalDetails, sqlx::Error> {
    Ok(ArrivalDetails {
        entry_instructions: row.try_get(first)?,
        entry_code: row.try_get(first + 1)?,
        wifi_name: row.try_get(first + 2)?,
        wifi_password: row.try_get(first + 3)?,
        checkout_instructions: row.try_get(first + 4)?,
    })
}

fn record_from(row: &PgRow) -> Result<Record, sqlx::Error> {
    let has_arrival: bool = row.try_get(14)?;
    let arrival = details_from(row, 15)?;
    Ok(Record {
        booking_id: row.try_get(0)?,
        listing_id: row.try_get(1)?,
        listing_title: row.try_get(2)?,
        guest_id: row.try_get(3)?,
        host_id: row.try_get(4)?,
        status: row.try_get(5)?,
        starts_on: row.try_get::<NaiveDate, _>(6)?,
        ends_on: row.try_get::<NaiveDate, _>(7)?,
        approved_at: row.try_get(8)?,
        schedule: schedule_from(row, 9)?,
        checked_in_at: row.try_get(12)?,
        checked_out_at: row.try_get(13)?,
        payment_due: row.try_get(26)?,
        arrival: has_arrival.then_some(arrival),
        address: Address {
            line1: row.try_get(20)?,
            line2: row.try_get(21)?,
            city: row.try_get(22)?,
            region: row.try_get(23)?,
            postal_code: row.try_get(24)?,
            country_code: row.try_get(25)?,
        },
    })
}

fn failed(context: &'static str) -> impl Fn(sqlx::Error) -> Error {
    move |error| Error::Database(context, error)
}

#[async_trait]
impl StayStore for PostgresStayStore {
    async fn stay(&self, actor_id: Uuid, booking_id: Uuid) -> Result<Record, Error> {
        self.find_stay(actor_id, booking_id)
            .await
            .map_err(failed("select stay"))?
            .ok_or(Error::StayNotFound)
    }

    async fn check_in(
        &self,
        guest_id: Uuid,
        booking_id: Uuid,
        at: DateTime<Utc>,
    ) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, guest_id)
            .await
            .map_err(failed("begin transaction"))?;
        sqlx::query(
            "INSERT INTO app.booking_stays (booking_id, guest_id, checked_in_at)
             SELECT b.id, b.guest_id, $3 FROM app.bookings b
             WHERE b.id = $1 AND b.guest_id = $2 AND b.status = 'confirmed'
               AND (NOT b.pays_here OR EXISTS (
                   SELECT 1 FROM app.guest_payments p WHERE p.booking_id = b.id AND p.status = 'paid'
               ))
             ON CONFLICT (booking_id) DO NOTHING",
        )
        .bind(booking_id)
        .bind(guest_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(failed("record check-in"))?;
        tx.commit().await.map_err(failed("commit transaction"))
    }

    async fn check_out(
        &self,
        guest_id: Uuid,
        booking_id: Uuid,
        at: DateTime<Utc>,
    ) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, guest_id)
            .await
            .map_err(failed("begin transaction"))?;
        let updated = sqlx::query(
            "UPDATE app.booking_stays SET checked_out_at = $3
             WHERE booking_id = $1 AND guest_id = $2 AND checked_out_at IS NULL",
        )
        .bind(booking_id)
        .bind(guest_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(failed("record check-out"))?;
        if updated.rows_affected() == 0 {
            return Err(Error::CheckOutClosed);
        }
        tx.commit().await.map_err(failed("commit transaction"))
    }

    async fn complete_finished(&self, batch_size: i32) -> Result<i64, Error> {
        sqlx::query_scalar("SELECT count(*) FROM app.complete_finished_stays($1)")
            .bind(batch_size)
            .fetch_one(&self.pool)
            .await
            .map_err(failed("complete stays"))
    }
}

#[async_trait]
impl GuideStore for PostgresStayStore {
    async fn guide(&self, host_id: Uuid, listing_id: Uuid) -> Result<ArrivalGuide, Error> {
        self.find_guide(host_id, listing_id)
            .await
            .map_err(failed("select arrival guide"))?
            .ok_or(Error::ListingNotFound)
    }

    async fn save_guide(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        input: &GuideInput,
        at: DateTime<Utc>,
    ) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, host_id)
            .await
            .map_err(failed("begin transaction"))?;
        let locked: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                 SELECT 1 FROM app.bookings b
                 JOIN app.listings l ON l.id = b.listing_id
                 WHERE l.id = $1 AND l.host_id = $2 AND b.status = 'confirmed'
                   AND (now() AT TIME ZONE l.time_zone)::date BETWEEN b.starts_on AND b.ends_on
                   AND (l.check_in_time, l.check_out_time, l.time_zone) IS DISTINCT FROM ($3::time, $4::time, $5::text))",
        )
        .bind(listing_id)
        .bind(host_id)
        .bind(&input.schedule.check_in_time)
        .bind(&input.schedule.check_out_time)
        .bind(&input.schedule.time_zone)
        .fetch_one(&mut *tx)
        .await
        .map_err(failed("check for a current guest"))?;
        if locked {
            return Err(Error::ScheduleLocked);
        }
        let updated = sqlx::query(
            "UPDATE app.listings
             SET check_in_time = $3::time, check_out_time = $4::time, time_zone = $5, updated_at = $6
             WHERE id = $1 AND host_id = $2",
        )
        .bind(listing_id)
        .bind(host_id)
        .bind(&input.schedule.check_in_time)
        .bind(&input.schedule.check_out_time)
        .bind(&input.schedule.time_zone)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(failed("update listing schedule"))?;
        if updated.rows_affected() == 0 {
            return Err(Error::ListingNotFound);
        }
        sqlx::query(
            "INSERT INTO app.listing_arrival_guides
                 (listing_id, host_id, entry_instructions, entry_code, wifi_name, wifi_password, checkout_instructions, updated_at)
             VALUES ($1, $2, $3, NULLIF($4, ''), NULLIF($5, ''), NULLIF($6, ''), NULLIF($7, ''), $8)
             ON CONFLICT (listing_id) DO UPDATE
             SET entry_instructions = EXCLUDED.entry_instructions, entry_code = EXCLUDED.entry_code,
                 wifi_name = EXCLUDED.wifi_name, wifi_password = EXCLUDED.wifi_password,
                 checkout_instructions = EXCLUDED.checkout_instructions, updated_at = EXCLUDED.updated_at",
        )
        .bind(listing_id)
        .bind(host_id)
        .bind(&input.details.entry_instructions)
        .bind(&input.details.entry_code)
        .bind(&input.details.wifi_name)
        .bind(&input.details.wifi_password)
        .bind(&input.details.checkout_instructions)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(failed("save arrival guide"))?;
        tx.commit().await.map_err(failed("commit transaction"))
    }
}
