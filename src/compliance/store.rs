use async_trait::async_trait;
use chrono::NaiveDate;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::{Consent, Error, Store};
use crate::db;

pub struct PostgresComplianceStore {
    pool: PgPool,
}

impl PostgresComplianceStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

async fn ensure_account(
    connection: &mut PgConnection,
    account_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO app.accounts (id) VALUES ($1) ON CONFLICT (id) DO NOTHING")
        .bind(account_id)
        .execute(connection)
        .await?;
    Ok(())
}

#[async_trait]
impl Store for PostgresComplianceStore {
    async fn save_age(&self, account_id: Uuid, date_of_birth: NaiveDate) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, account_id).await?;
        ensure_account(&mut tx, account_id).await?;
        sqlx::query(
            "INSERT INTO app.age_confirmations (account_id, date_of_birth) VALUES ($1, $2) ON CONFLICT (account_id) DO NOTHING",
        )
        .bind(account_id)
        .bind(date_of_birth)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn has_age(&self, account_id: Uuid) -> Result<bool, Error> {
        let mut tx = db::user_tx(&self.pool, account_id).await?;
        let confirmed = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM app.age_confirmations WHERE account_id = $1)",
        )
        .bind(account_id)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(confirmed)
    }

    async fn save_consent(&self, consent: &Consent) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, consent.account_id).await?;
        ensure_account(&mut tx, consent.account_id).await?;
        sqlx::query(
            "INSERT INTO app.consents (id, account_id, kind, policy_version, granted_at)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (account_id, kind, policy_version) DO UPDATE SET withdrawn_at = NULL",
        )
        .bind(consent.id)
        .bind(consent.account_id)
        .bind(&consent.kind)
        .bind(&consent.policy_version)
        .bind(consent.granted_at)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn has_consent(&self, account_id: Uuid, kind: &str) -> Result<bool, Error> {
        let mut tx = db::user_tx(&self.pool, account_id).await?;
        let granted = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM app.consents WHERE account_id = $1 AND kind = $2 AND withdrawn_at IS NULL)",
        )
        .bind(account_id)
        .bind(kind)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(granted)
    }
}
