use async_trait::async_trait;
use chrono::NaiveDate;
use sqlx::PgPool;
use uuid::Uuid;

use super::{CheckoutListing, Error, Listings, Stay};
use crate::db;

pub struct PostgresCheckoutStore {
    pool: PgPool,
}

impl PostgresCheckoutStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

const MOST_BOOKED_RANGES: i32 = 500;

fn failed(context: &'static str) -> impl Fn(sqlx::Error) -> Error {
    move |error| Error::Database(context, error)
}

#[async_trait]
impl Listings for PostgresCheckoutStore {
    async fn listing(
        &self,
        guest_id: Uuid,
        listing_id: Uuid,
    ) -> Result<Option<CheckoutListing>, Error> {
        let mut tx = db::user_tx(&self.pool, guest_id)
            .await
            .map_err(failed("begin transaction"))?;
        let row: Option<(Uuid, String, bool, bool, Option<String>)> = sqlx::query_as(
            "SELECT l.host_id, l.time_zone, app.listing_open_for_booking(l.id),
                    app.listing_awaits_calendar(l.id), l.booking_url
             FROM app.listings l
             WHERE l.id = $1 AND l.status = 'published' AND NOT app.listing_taken_down(l.id)",
        )
        .bind(listing_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(failed("look up listing"))?;
        tx.commit().await.map_err(failed("commit transaction"))?;
        Ok(row.map(
            |(host_id, time_zone, open_for_booking, awaits_calendar, booking_url)| {
                CheckoutListing {
                    host_id,
                    time_zone,
                    open_for_booking,
                    awaits_calendar,
                    booking_url,
                }
            },
        ))
    }

    async fn dates_taken(
        &self,
        listing_id: Uuid,
        starts_on: NaiveDate,
        ends_on: NaiveDate,
    ) -> Result<bool, Error> {
        let mut tx = db::public_tx(&self.pool)
            .await
            .map_err(failed("begin transaction"))?;
        let taken: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1 FROM app.listing_booked_dates($1, $2, $4) held
                WHERE held.starts_on < $3 AND held.ends_on > $2
             )",
        )
        .bind(listing_id)
        .bind(starts_on)
        .bind(ends_on)
        .bind(MOST_BOOKED_RANGES)
        .fetch_one(&mut *tx)
        .await
        .map_err(failed("look up booked dates"))?;
        tx.commit().await.map_err(failed("commit transaction"))?;
        Ok(taken)
    }

    async fn record_visit(
        &self,
        guest_id: Uuid,
        stay: &Stay,
        quoted_cleaning_cents: Option<i64>,
        sent_email: Option<&str>,
    ) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, guest_id)
            .await
            .map_err(failed("begin transaction"))?;
        sqlx::query("SELECT app.open_site_booking($1, $2, $3, $4, $5)")
            .bind(stay.listing_id)
            .bind(stay.starts_on)
            .bind(stay.ends_on)
            .bind(quoted_cleaning_cents)
            .bind(sent_email)
            .execute(&mut *tx)
            .await
            .map_err(failed("record visit to host site"))?;
        tx.commit().await.map_err(failed("commit transaction"))
    }
}
