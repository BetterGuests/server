use async_trait::async_trait;
use sqlx::PgPool;
use uuid::Uuid;

use super::{Account, AccountStore, Error, NameStore};
use crate::db;

#[derive(Clone)]
pub struct PostgresAccountStore {
    pool: PgPool,
}

impl PostgresAccountStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub async fn clerk_user_id(&self, account_id: Uuid) -> Result<String, sqlx::Error> {
        let mut tx = db::user_tx(&self.pool, account_id).await?;
        let found = sqlx::query_scalar(
            "SELECT COALESCE(clerk_user_id, '') FROM app.accounts WHERE id = $1",
        )
        .bind(account_id)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(found)
    }
}

#[async_trait]
impl AccountStore for PostgresAccountStore {
    async fn ensure(&self, account: &Account) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, account.id).await?;
        let inserted = sqlx::query(
            "INSERT INTO app.accounts (id, clerk_user_id) VALUES ($1, NULLIF($2, '')) ON CONFLICT DO NOTHING",
        )
        .bind(account.id)
        .bind(&account.clerk_user_id)
        .execute(&mut *tx)
        .await?;
        if inserted.rows_affected() == 0 {
            let exists: bool =
                sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM app.accounts WHERE id = $1)")
                    .bind(account.id)
                    .fetch_one(&mut *tx)
                    .await?;
            if !exists {
                return Err(Error::SignUpTaken);
            }
        }
        tx.commit().await?;
        Ok(())
    }
}

#[async_trait]
impl NameStore for PostgresAccountStore {
    async fn remember(
        &self,
        account_id: Uuid,
        display_name: &str,
        avatar_url: &str,
    ) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, account_id).await?;
        sqlx::query(
            "INSERT INTO app.account_names (account_id, display_name, avatar_url) VALUES ($1, $2, NULLIF($3, ''))
             ON CONFLICT (account_id) DO UPDATE
             SET display_name = EXCLUDED.display_name, avatar_url = EXCLUDED.avatar_url, updated_at = now()",
        )
        .bind(account_id)
        .bind(display_name)
        .bind(avatar_url)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}
