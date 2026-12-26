use async_trait::async_trait;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::{Blocker, Closure, Error, Store};
use crate::auth::{BoxError, DeletionChecker};
use crate::db;

const RESTRICT_VIOLATION: &str = "23001";

pub struct PostgresAccountDeletionStore {
    pool: PgPool,
}

impl PostgresAccountDeletionStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    async fn read_clerk_user_id(&self, account_id: Uuid) -> Result<String, sqlx::Error> {
        let mut tx = db::user_tx(&self.pool, account_id).await?;
        let clerk_user_id = sqlx::query_scalar(
            "SELECT COALESCE(clerk_user_id, '') FROM app.accounts WHERE id = $1",
        )
        .bind(account_id)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(clerk_user_id)
    }

    async fn blocker_rows(&self, account_id: Uuid) -> Result<Vec<Blocker>, sqlx::Error> {
        let mut tx = db::user_tx(&self.pool, account_id).await?;
        let rows = sqlx::query(
            "SELECT reason, booking_id, listing_title FROM app.account_deletion_blockers()",
        )
        .fetch_all(&mut *tx)
        .await?;
        let blockers = rows
            .iter()
            .map(|row| {
                Ok(Blocker {
                    reason: row.try_get(0)?,
                    booking_id: row.try_get(1)?,
                    listing_title: row.try_get(2)?,
                })
            })
            .collect::<Result<Vec<_>, sqlx::Error>>()?;
        tx.commit().await?;
        Ok(blockers)
    }

    async fn hosted_stay_ids(&self, account_id: Uuid) -> Result<Vec<Uuid>, sqlx::Error> {
        let mut tx = db::user_tx(&self.pool, account_id).await?;
        let ids = sqlx::query_scalar("SELECT booking_id FROM app.account_hosted_stays_ahead()")
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(ids)
    }

    async fn count_trips(&self, account_id: Uuid) -> Result<i64, sqlx::Error> {
        let mut tx = db::user_tx(&self.pool, account_id).await?;
        let trips: i32 = sqlx::query_scalar("SELECT app.account_trips_ahead()")
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(i64::from(trips))
    }

    async fn erase(&self, account_id: Uuid, emails: &[String]) -> Result<(), sqlx::Error> {
        let mut tx = db::user_tx(&self.pool, account_id).await?;
        sqlx::query("SELECT app.delete_account_data($1)")
            .bind(emails)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "DELETE FROM app.account_identifiers WHERE account_id = $1 AND NOT app.is_banned($1)",
        )
        .bind(account_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM app.oauth_tokens WHERE account_id = $1")
            .bind(account_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM app.oauth_codes WHERE account_id = $1")
            .bind(account_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM app.host_pms_sign_ins WHERE host_id = $1")
            .bind(account_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "DELETE FROM app.listing_payment_links
             WHERE listing_id IN (SELECT id FROM app.listings WHERE host_id = $1)",
        )
        .bind(account_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM app.listing_pms_properties WHERE host_id = $1")
            .bind(account_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await
    }
}

#[async_trait]
impl Store for PostgresAccountDeletionStore {
    async fn clerk_user_id(&self, account_id: Uuid) -> Result<String, Error> {
        self.read_clerk_user_id(account_id)
            .await
            .map_err(|error| Error::Database("read sign-up", error))
    }

    async fn blockers(&self, account_id: Uuid) -> Result<Vec<Blocker>, Error> {
        self.blocker_rows(account_id)
            .await
            .map_err(|error| Error::Database("list deletion blockers", error))
    }

    async fn hosted_stays_ahead(&self, account_id: Uuid) -> Result<Vec<Uuid>, Error> {
        self.hosted_stay_ids(account_id)
            .await
            .map_err(|error| Error::Database("list hosted stays", error))
    }

    async fn trips_ahead(&self, account_id: Uuid) -> Result<i64, Error> {
        self.count_trips(account_id)
            .await
            .map_err(|error| Error::Database("count trips", error))
    }

    async fn delete_data(&self, account_id: Uuid, emails: &[String]) -> Result<(), Error> {
        self.erase(account_id, emails).await.map_err(|error| {
            if db::error_code(&error).as_deref() == Some(RESTRICT_VIOLATION) {
                Error::Blocked(None)
            } else {
                Error::Database("delete account data", error)
            }
        })
    }

    async fn remove_finished_stay_data(&self) -> Result<(), Error> {
        sqlx::query("SELECT app.remove_finished_stay_data()")
            .execute(&self.pool)
            .await
            .map_err(|error| Error::Database("remove finished stay data", error))?;
        Ok(())
    }

    async fn closures(&self, limit: i32) -> Result<Vec<Closure>, Error> {
        let listing = |error| Error::Database("list sign-ins to remove", error);
        let rows =
            sqlx::query("SELECT account_id, clerk_user_id FROM app.account_signins_to_remove($1)")
                .bind(limit)
                .fetch_all(&self.pool)
                .await
                .map_err(listing)?;
        rows.iter()
            .map(|row| {
                Ok(Closure {
                    account_id: row.try_get(0).map_err(listing)?,
                    clerk_user_id: row.try_get(1).map_err(listing)?,
                })
            })
            .collect()
    }

    async fn mark_sign_in_removed(&self, account_id: Uuid) -> Result<(), Error> {
        sqlx::query("SELECT app.mark_account_signin_removed($1)")
            .bind(account_id)
            .execute(&self.pool)
            .await
            .map_err(|error| Error::Database("mark sign-in removed", error))?;
        Ok(())
    }
}

#[async_trait]
impl DeletionChecker for PostgresAccountDeletionStore {
    async fn is_deleted(&self, account_id: Uuid) -> Result<bool, BoxError> {
        sqlx::query_scalar("SELECT app.account_is_deleted($1)")
            .bind(account_id)
            .fetch_one(&self.pool)
            .await
            .map_err(|error| format!("check account deletion: {error}").into())
    }
}
