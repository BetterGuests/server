use async_trait::async_trait;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::{Error, Store};
use crate::db;

pub struct PostgresStore {
    pool: PgPool,
}

impl PostgresStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    async fn begin(&self, account_id: Uuid) -> Result<db::Tx, Error> {
        db::user_tx(&self.pool, account_id)
            .await
            .map_err(failed("begin transaction"))
    }
}

fn failed(context: &'static str) -> impl Fn(sqlx::Error) -> Error {
    move |error| Error::Database(context, error)
}

async fn require_own_listing(
    connection: &mut PgConnection,
    host_id: Uuid,
    listing_id: Uuid,
) -> Result<(), Error> {
    let owned: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM app.listings WHERE id = $1 AND host_id = $2)",
    )
    .bind(listing_id)
    .bind(host_id)
    .fetch_one(connection)
    .await
    .map_err(failed("find listing"))?;
    if owned {
        Ok(())
    } else {
        Err(Error::ListingNotFound)
    }
}

#[async_trait]
impl Store for PostgresStore {
    async fn find(&self, host_id: Uuid, listing_id: Uuid) -> Result<Option<String>, Error> {
        let mut tx = self.begin(host_id).await?;
        require_own_listing(&mut tx, host_id, listing_id).await?;
        let url =
            sqlx::query_scalar("SELECT url FROM app.listing_payment_links WHERE listing_id = $1")
                .bind(listing_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(failed("load payment link"))?;
        tx.commit().await.map_err(failed("commit transaction"))?;
        Ok(url)
    }

    async fn save(&self, host_id: Uuid, listing_id: Uuid, url: &str) -> Result<(), Error> {
        let mut tx = self.begin(host_id).await?;
        require_own_listing(&mut tx, host_id, listing_id).await?;
        sqlx::query(
            "INSERT INTO app.listing_payment_links (listing_id, url) VALUES ($1, $2)
             ON CONFLICT (listing_id) DO UPDATE SET url = EXCLUDED.url, updated_at = now()",
        )
        .bind(listing_id)
        .bind(url)
        .execute(&mut *tx)
        .await
        .map_err(failed("save payment link"))?;
        tx.commit().await.map_err(failed("commit transaction"))
    }

    async fn remove(&self, host_id: Uuid, listing_id: Uuid) -> Result<(), Error> {
        let mut tx = self.begin(host_id).await?;
        require_own_listing(&mut tx, host_id, listing_id).await?;
        sqlx::query("DELETE FROM app.listing_payment_links WHERE listing_id = $1")
            .bind(listing_id)
            .execute(&mut *tx)
            .await
            .map_err(failed("remove payment link"))?;
        tx.commit().await.map_err(failed("commit transaction"))
    }

    async fn for_booking(&self, guest_id: Uuid, booking_id: Uuid) -> Result<Option<String>, Error> {
        let mut tx = self.begin(guest_id).await?;
        let url: Option<String> = sqlx::query_scalar("SELECT app.booking_payment_link($1)")
            .bind(booking_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(failed("load booking payment link"))?;
        tx.commit().await.map_err(failed("commit transaction"))?;
        Ok(url)
    }
}
