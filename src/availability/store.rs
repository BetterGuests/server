use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::{BookedRange, Error, Store};
use crate::db;

#[derive(Clone)]
pub struct PostgresAvailabilityStore {
    pool: PgPool,
}

impl PostgresAvailabilityStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl Store for PostgresAvailabilityStore {
    async fn booked_ranges(
        &self,
        listing_id: Uuid,
        earliest_checkout: DateTime<Utc>,
        limit: i32,
    ) -> Result<Vec<BookedRange>, Error> {
        let mut tx = db::public_tx(&self.pool)
            .await
            .map_err(|error| Error::Database("begin transaction", error))?;
        let published: bool = sqlx::query_scalar(
            "SELECT EXISTS (
				SELECT 1 FROM app.listings
				WHERE id = $1 AND status = 'published' AND NOT app.listing_taken_down(id))",
        )
        .bind(listing_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|error| Error::Database("look up listing", error))?;
        if !published {
            return Err(Error::ListingNotFound);
        }

        let rows =
            sqlx::query("SELECT starts_on, ends_on FROM app.listing_booked_dates($1, $2, $3)")
                .bind(listing_id)
                .bind(earliest_checkout.date_naive())
                .bind(limit)
                .fetch_all(&mut *tx)
                .await
                .map_err(|error| Error::Database("query booked dates", error))?;
        let ranges = rows
            .iter()
            .map(|row| {
                Ok(BookedRange {
                    starts_on: date_only(row.try_get(0)?),
                    ends_on: date_only(row.try_get(1)?),
                })
            })
            .collect::<Result<Vec<_>, sqlx::Error>>()
            .map_err(|error| Error::Database("scan booked dates", error))?;
        tx.commit()
            .await
            .map_err(|error| Error::Database("commit transaction", error))?;
        Ok(ranges)
    }
}

fn date_only(date: NaiveDate) -> String {
    date.format("%Y-%m-%d").to_string()
}
