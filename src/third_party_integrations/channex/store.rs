use async_trait::async_trait;
use chrono::{DateTime, Days, NaiveDate, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use super::changes::HORIZON_DAYS;
use super::{Changes, Connection, Error, NightChange, Place, Status, Store};
use crate::db;

const FEED_NAME: &str = "Channex";
const FEED_ADDRESS: &str = "channex";
const FAR_FUTURE_DAYS: u64 = 5 * 365;

pub struct PostgresStore {
    pool: PgPool,
}

type ConnectionRow = (
    Uuid,
    Option<String>,
    Option<DateTime<Utc>>,
    Option<DateTime<Utc>>,
    String,
);

fn failed(context: &'static str) -> impl Fn(sqlx::Error) -> Error {
    move |error| Error::Database(context, error)
}

async fn commit(tx: db::Tx) -> Result<(), Error> {
    tx.commit().await.map_err(failed("commit transaction"))
}

impl PostgresStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    async fn host_tx(&self, host_id: Uuid) -> Result<db::Tx, Error> {
        db::user_tx(&self.pool, host_id)
            .await
            .map_err(failed("begin transaction"))
    }

    async fn owner_of(&self, code: &str) -> Result<(Uuid, Uuid), Error> {
        let mut tx = db::public_tx(&self.pool)
            .await
            .map_err(failed("begin transaction"))?;
        let found: Option<(Uuid, Uuid)> =
            sqlx::query_as("SELECT listing_id, host_id FROM app.channex_link($1)")
                .bind(code)
                .fetch_optional(&mut *tx)
                .await
                .map_err(failed("find channex link"))?;
        commit(tx).await?;
        found.ok_or(Error::UnknownCode)
    }
}

#[async_trait]
impl Store for PostgresStore {
    async fn connections(&self, host_id: Uuid) -> Result<Vec<Connection>, Error> {
        let mut tx = self.host_tx(host_id).await?;
        let rows: Vec<ConnectionRow> = sqlx::query_as(
            "SELECT listing_id, code, tested_at, last_update_at, problem
             FROM app.listing_channex_links WHERE host_id = $1 ORDER BY created_at, listing_id",
        )
        .bind(host_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(failed("list channex links"))?;
        commit(tx).await?;
        Ok(rows
            .into_iter()
            .map(
                |(listing_id, code, tested_at, last_update_at, problem)| Connection {
                    listing_id,
                    status: match (&code, last_update_at) {
                        (None, _) => Status::Disconnected,
                        (Some(_), None) => Status::Waiting,
                        (Some(_), Some(_)) => Status::Connected,
                    },
                    code: code.unwrap_or_default(),
                    tested_at,
                    last_update_at,
                    problem,
                },
            )
            .collect())
    }

    async fn connect(&self, host_id: Uuid, listing_id: Uuid, code: &str) -> Result<(), Error> {
        let mut tx = self.host_tx(host_id).await?;
        let owned: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM app.listings WHERE id = $1 AND host_id = $2")
                .bind(listing_id)
                .bind(host_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(failed("find listing"))?;
        if owned.is_none() {
            return Err(Error::ListingNotFound);
        }
        sqlx::query(
            "INSERT INTO app.listing_calendar_feeds (id, listing_id, host_id, name, url, source)
             VALUES ($1, $2, $3, $4, $5, 'channex') ON CONFLICT (listing_id, url) DO NOTHING",
        )
        .bind(Uuid::new_v4())
        .bind(listing_id)
        .bind(host_id)
        .bind(FEED_NAME)
        .bind(FEED_ADDRESS)
        .execute(&mut *tx)
        .await
        .map_err(failed("add channex calendar"))?;
        // Nothing has been heard over the new code yet, so the listing goes back to waiting.
        sqlx::query(
            "INSERT INTO app.listing_channex_links (listing_id, host_id, feed_id, code)
             SELECT $1, $2, f.id, $3 FROM app.listing_calendar_feeds f
             WHERE f.listing_id = $1 AND f.source = 'channex'
             ON CONFLICT (listing_id) DO UPDATE
             SET code = EXCLUDED.code, tested_at = NULL, last_update_at = NULL, problem = ''",
        )
        .bind(listing_id)
        .bind(host_id)
        .bind(code)
        .execute(&mut *tx)
        .await
        .map_err(failed("save channex link"))?;
        commit(tx).await
    }

    async fn disconnect(&self, host_id: Uuid, listing_id: Uuid) -> Result<(), Error> {
        let mut tx = self.host_tx(host_id).await?;
        let updated = sqlx::query(
            "UPDATE app.listing_channex_links SET code = NULL, problem = ''
             WHERE listing_id = $1 AND host_id = $2",
        )
        .bind(listing_id)
        .bind(host_id)
        .execute(&mut *tx)
        .await
        .map_err(failed("disconnect channex"))?;
        if updated.rows_affected() == 0 {
            return Err(Error::NotConnected);
        }
        commit(tx).await
    }

    async fn release(&self, host_id: Uuid, listing_id: Uuid) -> Result<(), Error> {
        let mut tx = self.host_tx(host_id).await?;
        let code: Option<String> = sqlx::query_scalar(
            "SELECT code FROM app.listing_channex_links
             WHERE listing_id = $1 AND host_id = $2 FOR UPDATE",
        )
        .bind(listing_id)
        .bind(host_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(failed("find channex link"))?
        .ok_or(Error::NotConnected)?;
        if code.is_some() {
            return Err(Error::StillConnected);
        }
        sqlx::query(
            "DELETE FROM app.listing_night_rates r USING app.listing_channex_nights n
             WHERE r.listing_id = $1 AND n.listing_id = r.listing_id AND n.night = r.night AND n.sets_price",
        )
        .bind(listing_id)
        .execute(&mut *tx)
        .await
        .map_err(failed("clear synced prices"))?;
        sqlx::query(
            "DELETE FROM app.listing_calendar_feeds WHERE listing_id = $1 AND source = 'channex'",
        )
        .bind(listing_id)
        .execute(&mut *tx)
        .await
        .map_err(failed("open synced dates"))?;
        commit(tx).await
    }

    async fn place(&self, code: &str, tested: bool) -> Result<Place, Error> {
        let (listing_id, host_id) = self.owner_of(code).await?;
        let mut tx = self.host_tx(host_id).await?;
        if tested {
            sqlx::query("UPDATE app.listing_channex_links SET tested_at = now() WHERE code = $1")
                .bind(code)
                .execute(&mut *tx)
                .await
                .map_err(failed("record channex test"))?;
        }
        let found: Option<(String, i32)> =
            sqlx::query_as("SELECT title, max_guests FROM app.listings WHERE id = $1")
                .bind(listing_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(failed("read listing"))?;
        commit(tx).await?;
        let (title, max_guests) = found.ok_or(Error::UnknownCode)?;
        Ok(Place {
            listing_id,
            title,
            max_guests,
        })
    }

    async fn apply(&self, code: &str, changes: &Changes, today: NaiveDate) -> Result<(), Error> {
        let (listing_id, host_id) = self.owner_of(code).await?;
        let mut tx = self.host_tx(host_id).await?;
        // Updates to one listing take turns on this lock, and a code replaced since the lookup
        // above no longer matches.
        let feed_id: Uuid = sqlx::query_scalar(
            "SELECT feed_id FROM app.listing_channex_links
             WHERE listing_id = $1 AND code = $2 FOR UPDATE",
        )
        .bind(listing_id)
        .bind(code)
        .fetch_optional(&mut *tx)
        .await
        .map_err(failed("lock channex link"))?
        .ok_or(Error::UnknownCode)?;

        let nights: Vec<NaiveDate> = changes.nights.keys().copied().collect();
        fn column<T>(
            changes: &Changes,
            read: impl Fn(&NightChange) -> Option<T>,
        ) -> Vec<Option<T>> {
            changes.nights.values().map(read).collect()
        }
        sqlx::query(
            "INSERT INTO app.listing_channex_nights AS n
                 (listing_id, night, sold_out, stop_sell, closed_to_arrival, closed_to_departure, max_stay, sets_price)
             SELECT $1, sent.* FROM unnest($2::date[], $3::bool[], $4::bool[], $5::bool[], $6::bool[], $7::int[], $8::bool[]) AS sent
             ON CONFLICT (listing_id, night) DO UPDATE SET
                 sold_out = COALESCE(EXCLUDED.sold_out, n.sold_out),
                 stop_sell = COALESCE(EXCLUDED.stop_sell, n.stop_sell),
                 closed_to_arrival = COALESCE(EXCLUDED.closed_to_arrival, n.closed_to_arrival),
                 closed_to_departure = COALESCE(EXCLUDED.closed_to_departure, n.closed_to_departure),
                 max_stay = COALESCE(EXCLUDED.max_stay, n.max_stay),
                 sets_price = n.sets_price OR EXCLUDED.sets_price",
        )
        .bind(listing_id)
        .bind(&nights)
        .bind(column(changes, |night| night.sold_out))
        .bind(column(changes, |night| night.stop_sell))
        .bind(column(changes, |night| night.closed_to_arrival))
        .bind(column(changes, |night| night.closed_to_departure))
        .bind(column(changes, |night| night.max_stay))
        .bind(column(changes, |night| {
            Some(night.price_cents.is_some() || night.minimum_nights.is_some())
        }))
        .execute(&mut *tx)
        .await
        .map_err(failed("save channex nights"))?;

        let prices = column(changes, |night| night.price_cents);
        let priced = prices.iter().any(Option::is_some);
        sqlx::query(
            "INSERT INTO app.listing_night_rates AS r (listing_id, night, price_cents, minimum_nights)
             SELECT $1, sent.night, sent.price, sent.minimum
             FROM unnest($2::date[], $3::int[], $4::int[]) AS sent (night, price, minimum)
             WHERE sent.price IS NOT NULL OR sent.minimum IS NOT NULL
             ON CONFLICT (listing_id, night) DO UPDATE SET
                 price_cents = COALESCE(EXCLUDED.price_cents, r.price_cents),
                 minimum_nights = COALESCE(EXCLUDED.minimum_nights, r.minimum_nights)",
        )
        .bind(listing_id)
        .bind(&nights)
        .bind(prices)
        .bind(column(changes, |night| night.minimum_nights))
        .execute(&mut *tx)
        .await
        .map_err(failed("save synced prices"))?;

        // A price problem stays visible until a usable price arrives.
        let has_availability: bool = sqlx::query_scalar(
            "UPDATE app.listing_channex_links SET
                 last_update_at = now(),
                 has_availability = has_availability OR $2,
                 problem = CASE WHEN $3::text IS NOT NULL THEN $3 WHEN $4 THEN '' ELSE problem END
             WHERE listing_id = $1 RETURNING has_availability",
        )
        .bind(listing_id)
        .bind(
            changes
                .nights
                .values()
                .any(|night| night.sold_out.is_some()),
        )
        .bind(changes.problem)
        .bind(priced)
        .fetch_one(&mut *tx)
        .await
        .map_err(failed("record channex update"))?;

        sqlx::query("DELETE FROM app.listing_calendar_blocks WHERE feed_id = $1")
            .bind(feed_id)
            .execute(&mut *tx)
            .await
            .map_err(failed("clear synced dates"))?;
        // Once a system has sent open dates, a night it never mentioned counts as closed.
        sqlx::query(
            "INSERT INTO app.listing_calendar_blocks (id, feed_id, listing_id, host_id, starts_on, ends_on)
             SELECT gen_random_uuid(), $1, $2, $3, min(closed.night),
                    CASE WHEN max(closed.night) >= $5::date THEN $6::date ELSE max(closed.night) + 1 END
             FROM (
                 SELECT day.night, day.night - (row_number() OVER (ORDER BY day.night))::int AS run
                 FROM (
                     SELECT $4::date + step AS night FROM generate_series(0, $5::date - $4::date) AS step
                 ) day
                 LEFT JOIN app.listing_channex_nights n ON n.listing_id = $2 AND n.night = day.night
                 WHERE COALESCE(n.sold_out, $7) OR COALESCE(n.stop_sell, false)
             ) closed
             GROUP BY closed.run",
        )
        .bind(feed_id)
        .bind(listing_id)
        .bind(host_id)
        .bind(today - Days::new(1))
        .bind(today + Days::new(HORIZON_DAYS))
        .bind(today + Days::new(FAR_FUTURE_DAYS))
        .bind(has_availability)
        .execute(&mut *tx)
        .await
        .map_err(failed("close synced dates"))?;
        commit(tx).await
    }
}
