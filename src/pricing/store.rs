use async_trait::async_trait;
use chrono::NaiveDate;
use sqlx::PgPool;
use uuid::Uuid;

use super::{Change, Dates, Error, Night, Quote, Rate, Rates, Store};
use crate::db;

pub struct PostgresPricingStore {
    pool: PgPool,
}

fn failed(context: &'static str) -> impl Fn(sqlx::Error) -> Error {
    move |error| Error::Database(context, error)
}

fn date_text(date: NaiveDate) -> String {
    date.format("%Y-%m-%d").to_string()
}

fn column(value: Option<i64>) -> Result<Option<i32>, Error> {
    value
        .map(i32::try_from)
        .transpose()
        .map_err(|error| Error::Database("save night rates", sqlx::Error::Encode(error.into())))
}

impl PostgresPricingStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    async fn owner_tx(&self, host_id: Uuid, listing_id: Uuid) -> Result<db::Tx, Error> {
        let mut tx = db::user_tx(&self.pool, host_id)
            .await
            .map_err(failed("begin transaction"))?;
        let owner: Option<Uuid> =
            sqlx::query_scalar("SELECT host_id FROM app.listings WHERE id = $1")
                .bind(listing_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(failed("find listing"))?;
        match owner {
            None => Err(Error::ListingNotFound),
            Some(owner) if owner != host_id => Err(Error::NotListingOwner),
            Some(_) => Ok(tx),
        }
    }
}

#[async_trait]
impl Store for PostgresPricingStore {
    async fn quote(&self, listing_id: Uuid, stay: Dates) -> Result<Quote, Error> {
        let mut tx = db::public_tx(&self.pool)
            .await
            .map_err(failed("begin transaction"))?;
        let listing: Option<(String, i32)> = sqlx::query_as(
            "SELECT l.currency,
                    COALESCE((SELECT r.minimum_nights FROM app.listing_night_rates r WHERE r.listing_id = l.id AND r.night = $2), l.minimum_nights)
             FROM app.listings l
             WHERE l.id = $1 AND l.status = 'published' AND NOT app.listing_taken_down(l.id)",
        )
        .bind(listing_id)
        .bind(stay.from)
        .fetch_optional(&mut *tx)
        .await
        .map_err(failed("look up listing"))?;
        let (currency, minimum_nights) = listing.ok_or(Error::ListingNotFound)?;
        let prices: Vec<(NaiveDate, Option<i32>)> =
            sqlx::query_as("SELECT night, price_cents FROM app.stay_night_prices($1, $2, $3)")
                .bind(listing_id)
                .bind(stay.from)
                .bind(stay.to)
                .fetch_all(&mut *tx)
                .await
                .map_err(failed("query night prices"))?;
        let mut quote = Quote {
            currency,
            minimum_nights: minimum_nights.into(),
            ..Quote::default()
        };
        for (night, price) in prices {
            let price = i64::from(price.ok_or(Error::Unpriced)?);
            quote.nights.push(Night {
                date: date_text(night),
                price_cents: price,
            });
            quote.stay_cents += price;
        }
        tx.commit().await.map_err(failed("commit transaction"))?;
        quote.total_cents = quote.stay_cents;
        Ok(quote)
    }

    async fn time_zone(&self, host_id: Uuid, listing_id: Uuid) -> Result<String, Error> {
        let mut tx = self.owner_tx(host_id, listing_id).await?;
        let time_zone = sqlx::query_scalar("SELECT time_zone FROM app.listings WHERE id = $1")
            .bind(listing_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(failed("read time zone"))?;
        tx.commit().await.map_err(failed("commit transaction"))?;
        Ok(time_zone)
    }

    async fn rates(&self, host_id: Uuid, listing_id: Uuid, dates: Dates) -> Result<Rates, Error> {
        let mut tx = self.owner_tx(host_id, listing_id).await?;
        let (base_price_cents, minimum_nights): (i32, i32) = sqlx::query_as(
            "SELECT COALESCE(nightly_price_cents, 0), minimum_nights FROM app.listings WHERE id = $1",
        )
        .bind(listing_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(failed("read base price"))?;
        let rows: Vec<(NaiveDate, Option<i32>, Option<i32>)> = sqlx::query_as(
            "SELECT night, price_cents, minimum_nights FROM app.listing_night_rates
             WHERE listing_id = $1 AND night >= $2 AND night < $3 ORDER BY night",
        )
        .bind(listing_id)
        .bind(dates.from)
        .bind(dates.to)
        .fetch_all(&mut *tx)
        .await
        .map_err(failed("query night rates"))?;
        tx.commit().await.map_err(failed("commit transaction"))?;
        Ok(Rates {
            base_price_cents: base_price_cents.into(),
            minimum_nights: minimum_nights.into(),
            rates: rows
                .into_iter()
                .map(|(night, price, minimum)| Rate {
                    date: date_text(night),
                    price_cents: price.map(i64::from),
                    minimum_nights: minimum.map(i64::from),
                })
                .collect(),
        })
    }

    async fn set_rates(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        change: Change,
    ) -> Result<(), Error> {
        let mut tx = self.owner_tx(host_id, listing_id).await?;
        let synced: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1 FROM app.listing_channex_links
                WHERE listing_id = $1 AND code IS NOT NULL AND last_update_at IS NOT NULL
             )",
        )
        .bind(listing_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(failed("check for synced prices"))?;
        if synced {
            return Err(Error::Synced);
        }
        // These nights are the host's own again, so opening synced dates later must not clear them.
        sqlx::query(
            "UPDATE app.listing_channex_nights SET sets_price = false
             WHERE listing_id = $1 AND night >= $2 AND night < $3",
        )
        .bind(listing_id)
        .bind(change.dates.from)
        .bind(change.dates.to)
        .execute(&mut *tx)
        .await
        .map_err(failed("keep the host's own prices"))?;
        if change.price_cents.is_none() && change.minimum_nights.is_none() {
            sqlx::query(
                "DELETE FROM app.listing_night_rates WHERE listing_id = $1 AND night >= $2 AND night < $3",
            )
            .bind(listing_id)
            .bind(change.dates.from)
            .bind(change.dates.to)
            .execute(&mut *tx)
            .await
            .map_err(failed("clear night rates"))?;
        } else {
            sqlx::query(
                "INSERT INTO app.listing_night_rates (listing_id, night, price_cents, minimum_nights)
                 SELECT $1, $2::date + step, $4, $5 FROM generate_series(0, $3::date - $2::date - 1) AS step
                 ON CONFLICT (listing_id, night) DO UPDATE
                 SET price_cents = EXCLUDED.price_cents, minimum_nights = EXCLUDED.minimum_nights",
            )
            .bind(listing_id)
            .bind(change.dates.from)
            .bind(change.dates.to)
            .bind(column(change.price_cents)?)
            .bind(column(change.minimum_nights)?)
            .execute(&mut *tx)
            .await
            .map_err(failed("save night rates"))?;
        }
        tx.commit().await.map_err(failed("commit transaction"))
    }
}
