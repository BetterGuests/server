use std::collections::HashMap;

use async_trait::async_trait;
use sqlx::PgPool;
use uuid::Uuid;

use super::{Error, Percents, Store};
use crate::db;
use crate::guest_tier::Tier;

pub struct PostgresHostDiscountStore {
    pool: PgPool,
}

impl PostgresHostDiscountStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

fn failed(context: &'static str) -> impl Fn(sqlx::Error) -> Error {
    move |error| Error::Database(context, error)
}

#[async_trait]
impl Store for PostgresHostDiscountStore {
    async fn percents(&self, acting_user_id: Uuid, host_id: Uuid) -> Result<Percents, Error> {
        let mut tx = db::user_tx(&self.pool, acting_user_id)
            .await
            .map_err(failed("begin transaction"))?;
        let rows: Vec<(String, i32)> =
            sqlx::query_as("SELECT tier, percent FROM app.host_discount_percents($1)")
                .bind(host_id)
                .fetch_all(&mut *tx)
                .await
                .map_err(failed("query discount tiers"))?;
        tx.commit().await.map_err(failed("commit transaction"))?;
        Ok(rows
            .into_iter()
            .filter_map(|(tier, percent)| Some((Tier::parse(&tier)?, percent.into())))
            .collect())
    }

    async fn replace(&self, host_id: Uuid, percents: &Percents) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, host_id)
            .await
            .map_err(failed("begin transaction"))?;
        sqlx::query("INSERT INTO app.accounts (id) VALUES ($1) ON CONFLICT (id) DO NOTHING")
            .bind(host_id)
            .execute(&mut *tx)
            .await
            .map_err(failed("ensure host account"))?;
        for tier in Tier::ALL {
            let Some(percent) = percents.get(&tier) else {
                continue;
            };
            sqlx::query(
                "INSERT INTO app.host_discount_tiers (host_id, tier, percent) VALUES ($1, $2, $3)
                 ON CONFLICT (host_id, tier) DO UPDATE SET percent = EXCLUDED.percent",
            )
            .bind(host_id)
            .bind(tier.as_str())
            .bind(*percent)
            .execute(&mut *tx)
            .await
            .map_err(failed("save discount tier"))?;
        }
        tx.commit().await.map_err(failed("commit transaction"))
    }

    async fn listing_host(
        &self,
        acting_user_id: Uuid,
        listing_id: Uuid,
    ) -> Result<Option<Uuid>, Error> {
        let mut tx = db::user_tx(&self.pool, acting_user_id)
            .await
            .map_err(failed("find listing host"))?;
        let host_id = sqlx::query_scalar("SELECT host_id FROM app.listings WHERE id = $1")
            .bind(listing_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(failed("find listing host"))?;
        if host_id.is_some() {
            tx.commit().await.map_err(failed("find listing host"))?;
        }
        Ok(host_id)
    }

    async fn published_hosts(&self, acting_user_id: Uuid) -> Result<HashMap<Uuid, Uuid>, Error> {
        let mut tx = db::user_tx(&self.pool, acting_user_id)
            .await
            .map_err(failed("begin transaction"))?;
        let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT l.id, l.host_id
             FROM app.listings l
             WHERE l.status = 'published' AND NOT app.listing_taken_down(l.id)",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(failed("query published listing hosts"))?;
        tx.commit().await.map_err(failed("commit transaction"))?;
        Ok(rows.into_iter().collect())
    }
}
