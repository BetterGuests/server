use async_trait::async_trait;
use sqlx::PgPool;
use uuid::Uuid;

use super::{Error, Merchant, MerchantEvent, MerchantStore};
use crate::db;

#[derive(Clone)]
pub struct PostgresMerchantStore {
    pool: PgPool,
}

impl PostgresMerchantStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

fn failed(error: sqlx::Error) -> Error {
    Error::Other(error.into())
}

#[async_trait]
impl MerchantStore for PostgresMerchantStore {
    async fn merchant_for(&self, host_id: Uuid) -> Result<Option<Merchant>, Error> {
        let mut tx = db::user_tx(&self.pool, host_id).await.map_err(failed)?;
        let row: Option<(String, String, String, bool)> = sqlx::query_as(
            "
			SELECT merchant_id, onboarding_status, payment_status, deactivated
			FROM app.host_payment_merchants WHERE host_id = $1",
        )
        .bind(host_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(failed)?;
        tx.commit().await.map_err(failed)?;
        Ok(row.map(|(id, onboarding, payments, deactivated)| Merchant {
            id,
            onboarding,
            payments,
            deactivated,
        }))
    }

    async fn keep(&self, host_id: Uuid, merchant: &Merchant) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, host_id).await.map_err(failed)?;
        sqlx::query("INSERT INTO app.accounts (id) VALUES ($1) ON CONFLICT (id) DO NOTHING")
            .bind(host_id)
            .execute(&mut *tx)
            .await
            .map_err(failed)?;
        sqlx::query(
            "
			INSERT INTO app.host_payment_merchants
				(host_id, merchant_id, onboarding_status, payment_status, deactivated)
			VALUES ($1, $2, left($3, 64), left($4, 64), $5)
			ON CONFLICT (host_id) DO NOTHING",
        )
        .bind(host_id)
        .bind(&merchant.id)
        .bind(&merchant.onboarding)
        .bind(&merchant.payments)
        .bind(merchant.deactivated)
        .execute(&mut *tx)
        .await
        .map_err(failed)?;
        tx.commit().await.map_err(failed)
    }

    async fn record(&self, event: &MerchantEvent) -> Result<bool, Error> {
        sqlx::query_scalar("SELECT app.record_payment_merchant_event($1, $2, $3, $4, $5)")
            .bind(&event.merchant.id)
            .bind(&event.merchant.onboarding)
            .bind(&event.merchant.payments)
            .bind(event.merchant.deactivated)
            .bind(event.sent_at)
            .fetch_one(&self.pool)
            .await
            .map_err(failed)
    }
}
