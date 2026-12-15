use async_trait::async_trait;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::{AirbnbPrice, Error, Store};
use crate::db;

pub struct PostgresStore {
    pool: PgPool,
}

impl PostgresStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

fn failed(context: &'static str) -> impl Fn(sqlx::Error) -> Error {
    move |error| Error::Database(context, error)
}

async fn owns_listing(
    connection: &mut PgConnection,
    host_id: Uuid,
    listing_id: Uuid,
) -> Result<bool, Error> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM app.listings WHERE id = $1 AND host_id = $2)")
        .bind(listing_id)
        .bind(host_id)
        .fetch_one(connection)
        .await
        .map_err(failed("find listing"))
}

fn as_int(value: i64) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

pub async fn save_with(
    connection: &mut PgConnection,
    host_id: Uuid,
    listing_id: Uuid,
    price: &AirbnbPrice,
) -> Result<(), Error> {
    if !owns_listing(connection, host_id, listing_id).await? {
        return Err(Error::ListingNotFound);
    }
    sqlx::query(
        "INSERT INTO app.listing_airbnb_prices (listing_id, url, nightly_cents, cleaning_cents, guest_fee_bps)
         VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (listing_id) DO UPDATE SET
             url = EXCLUDED.url,
             nightly_cents = EXCLUDED.nightly_cents,
             cleaning_cents = EXCLUDED.cleaning_cents,
             guest_fee_bps = EXCLUDED.guest_fee_bps,
             updated_at = now()",
    )
    .bind(listing_id)
    .bind(&price.url)
    .bind(as_int(price.nightly_cents))
    .bind(as_int(price.cleaning_cents))
    .bind(as_int(price.guest_fee_bps))
    .execute(connection)
    .await
    .map_err(failed("save airbnb price"))?;
    Ok(())
}

#[async_trait]
impl Store for PostgresStore {
    async fn find(&self, host_id: Uuid, listing_id: Uuid) -> Result<Option<AirbnbPrice>, Error> {
        let mut tx = db::user_tx(&self.pool, host_id)
            .await
            .map_err(failed("begin transaction"))?;
        if !owns_listing(&mut tx, host_id, listing_id).await? {
            return Err(Error::ListingNotFound);
        }
        let row: Option<(String, i32, i32, i32)> = sqlx::query_as(
            "SELECT url, nightly_cents, cleaning_cents, guest_fee_bps
             FROM app.listing_airbnb_prices WHERE listing_id = $1",
        )
        .bind(listing_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(failed("load airbnb price"))?;
        tx.commit().await.map_err(failed("commit transaction"))?;
        Ok(row.map(|(url, nightly, cleaning, fee)| AirbnbPrice {
            url,
            nightly_cents: nightly.into(),
            cleaning_cents: cleaning.into(),
            guest_fee_bps: fee.into(),
        }))
    }

    async fn save(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        price: &AirbnbPrice,
    ) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, host_id)
            .await
            .map_err(failed("begin transaction"))?;
        save_with(&mut tx, host_id, listing_id, price).await?;
        tx.commit().await.map_err(failed("commit transaction"))
    }

    async fn remove(&self, host_id: Uuid, listing_id: Uuid) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, host_id)
            .await
            .map_err(failed("begin transaction"))?;
        if !owns_listing(&mut tx, host_id, listing_id).await? {
            return Err(Error::ListingNotFound);
        }
        sqlx::query("DELETE FROM app.listing_airbnb_prices WHERE listing_id = $1")
            .bind(listing_id)
            .execute(&mut *tx)
            .await
            .map_err(failed("remove airbnb price"))?;
        tx.commit().await.map_err(failed("commit transaction"))
    }
}
