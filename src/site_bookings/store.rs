use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::{Claimed, Error, Overview, SiteBooking};
use crate::db;

const MOST_LISTED: i64 = 200;

pub struct PostgresStore {
    pool: PgPool,
}

fn failed(action: &'static str) -> impl FnOnce(sqlx::Error) -> Error {
    move |source| Error::Database { action, source }
}

impl PostgresStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub async fn claim(&self) -> Result<Option<Claimed>, Error> {
        async {
            sqlx::query("SELECT * FROM app.claim_site_booking()")
                .fetch_optional(&self.pool)
                .await?
                .map(|row| {
                    Ok(Claimed {
                        id: row.try_get("claimed_id")?,
                        listing_id: row.try_get("claimed_listing")?,
                        host_id: row.try_get("claimed_host")?,
                        guest_id: row.try_get("claimed_guest")?,
                        starts_on: row.try_get("claimed_starts")?,
                        ends_on: row.try_get("claimed_ends")?,
                        reservation_id: row.try_get("claimed_reservation")?,
                        last_look: row.try_get("last_look")?,
                        before_stay: row.try_get("before_stay")?,
                    })
                })
                .transpose()
        }
        .await
        .map_err(failed("claim site booking"))
    }

    pub async fn record(
        &self,
        id: Uuid,
        reservation_id: i64,
        total_cents: Option<i64>,
    ) -> Result<Option<i64>, Error> {
        sqlx::query_scalar("SELECT app.record_site_booking($1, $2, $3)")
            .bind(id)
            .bind(reservation_id)
            .bind(total_cents)
            .fetch_one(&self.pool)
            .await
            .map_err(failed("record site booking"))
    }

    pub async fn end(&self, id: Uuid) -> Result<(), Error> {
        sqlx::query("SELECT app.end_site_booking($1)")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(failed("end site booking"))?;
        Ok(())
    }

    pub async fn overview(&self, host_id: Uuid) -> Result<Overview, Error> {
        async {
            let mut tx = db::user_tx(&self.pool, host_id).await?;
            let guests_sent = sqlx::query_scalar(
                "SELECT count(DISTINCT guest_id) FROM app.site_bookings WHERE host_id = $1",
            )
            .bind(host_id)
            .fetch_one(&mut *tx)
            .await?;
            let bookings = sqlx::query(
                "SELECT s.id, s.listing_id, l.title, s.starts_on, s.ends_on, s.status, s.total_cents,
                        c.amount_cents::bigint, c.status, s.booked_at
                 FROM app.site_bookings s
                 JOIN app.listings l ON l.id = s.listing_id
                 LEFT JOIN app.host_fee_charges c ON c.booking_id = s.id
                 WHERE s.host_id = $1 AND s.status IN ('booked', 'cancelled')
                 ORDER BY s.booked_at DESC
                 LIMIT $2",
            )
            .bind(host_id)
            .bind(MOST_LISTED)
            .fetch_all(&mut *tx)
            .await?
            .iter()
            .map(|row| {
                Ok(SiteBooking {
                    id: row.try_get(0)?,
                    listing_id: row.try_get(1)?,
                    listing_title: row.try_get(2)?,
                    starts_on: row.try_get(3)?,
                    ends_on: row.try_get(4)?,
                    status: row.try_get(5)?,
                    total_cents: row.try_get(6)?,
                    fee_cents: row.try_get(7)?,
                    fee_status: row.try_get(8)?,
                    booked_at: row.try_get(9)?,
                })
            })
            .collect::<Result<Vec<_>, sqlx::Error>>()?;
            tx.commit().await?;
            Ok(Overview {
                guests_sent,
                bookings,
            })
        }
        .await
        .map_err(failed("list site bookings"))
    }
}
