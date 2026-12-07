use anyhow::Context;
use async_trait::async_trait;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::{Facts, FactsStore};
use crate::db;

pub struct PostgresGuestTierStore {
    pool: PgPool,
}

impl PostgresGuestTierStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    async fn select(&self, guest_id: Uuid) -> Result<Facts, sqlx::Error> {
        let mut tx = db::user_tx(&self.pool, guest_id).await?;
        let row = sqlx::query(
            "SELECT banned, completed_stays, review_count, average_rating, recent_cancellations
             FROM app.guest_tier_facts($1)",
        )
        .bind(guest_id)
        .fetch_one(&mut *tx)
        .await?;
        let facts = Facts {
            id_verified: false,
            banned: row.try_get(0)?,
            completed_stays: row.try_get::<i32, _>(1)?.into(),
            review_count: row.try_get::<i32, _>(2)?.into(),
            average_rating: row.try_get(3)?,
            recent_cancellations: row.try_get::<i32, _>(4)?.into(),
        };
        tx.commit().await?;
        Ok(facts)
    }
}

#[async_trait]
impl FactsStore for PostgresGuestTierStore {
    async fn facts(&self, guest_id: Uuid) -> anyhow::Result<Facts> {
        self.select(guest_id)
            .await
            .context("select guest tier facts")
    }
}
