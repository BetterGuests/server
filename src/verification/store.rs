use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::{
    Attempt, CompletedReader, CompletedVerification, DeletionStore, DueVerification, Error,
    PauseApplier, RedactionMarker, RedactionStore, RequestedDeletion, ReviewState, Status,
    StatusReader,
};
use crate::db;

macro_rules! passed_verification {
    () => {
        "status = 'completed' AND revoked_at IS NULL AND (review_state IS NULL OR review_state = 'cleared')"
    };
}

#[derive(Clone)]
pub struct PostgresVerificationStore {
    pool: PgPool,
}

fn context(message: &'static str) -> impl Fn(sqlx::Error) -> Error {
    move |error| Error::Database(message, error)
}

impl PostgresVerificationStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub async fn has_completed(&self, account_id: Uuid) -> Result<bool, Error> {
        let completed = async {
            let mut tx = db::user_tx(&self.pool, account_id).await?;
            let completed: bool = sqlx::query_scalar(concat!(
                "SELECT EXISTS (SELECT 1 FROM app.identity_verifications WHERE account_id = $1 AND ",
                passed_verification!(),
                ")"
            ))
            .bind(account_id)
            .fetch_one(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(completed)
        };
        completed
            .await
            .map_err(context("check completed verification"))
    }

    pub async fn record_pass(
        &self,
        account_id: Uuid,
        reference: &str,
        at: DateTime<Utc>,
    ) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, account_id)
            .await
            .map_err(context("begin"))?;
        sqlx::query("INSERT INTO app.accounts (id) VALUES ($1) ON CONFLICT (id) DO NOTHING")
            .bind(account_id)
            .execute(&mut *tx)
            .await
            .map_err(context("ensure account"))?;
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO app.identity_verifications (id, account_id, persona_inquiry_id, status, created_at, updated_at) VALUES ($1,$2,$3,$4,$5,$5)")
            .bind(id)
            .bind(account_id)
            .bind(reference)
            .bind(Status::Created.as_str())
            .bind(at)
            .execute(&mut *tx)
            .await
            .map_err(context("insert verification"))?;
        sqlx::query("UPDATE app.identity_verifications SET status = $2, last_event_at = $3, updated_at = now() WHERE id = $1")
            .bind(id)
            .bind(Status::Completed.as_str())
            .bind(at)
            .execute(&mut *tx)
            .await
            .map_err(context("record passed verification"))?;
        tx.commit().await.map_err(context("commit"))
    }
}

#[async_trait]
impl CompletedReader for PostgresVerificationStore {
    async fn latest_completed(
        &self,
        account_id: Uuid,
    ) -> Result<Option<CompletedVerification>, Error> {
        let latest = async {
            let mut tx = db::user_tx(&self.pool, account_id).await?;
            let row = sqlx::query(concat!(
                "SELECT id, COALESCE(last_event_at, updated_at) FROM app.identity_verifications
			 WHERE account_id = $1 AND ",
                passed_verification!(),
                "
			 ORDER BY COALESCE(last_event_at, updated_at) DESC
			 LIMIT 1"
            ))
            .bind(account_id)
            .fetch_optional(&mut *tx)
            .await?;
            let Some(row) = row else {
                return Ok(None);
            };
            let completed = CompletedVerification {
                id: row.try_get(0)?,
                completed_at: row.try_get(1)?,
            };
            tx.commit().await?;
            Ok(Some(completed))
        };
        latest
            .await
            .map_err(context("latest completed verification"))
    }
}

#[async_trait]
impl StatusReader for PostgresVerificationStore {
    async fn attempts(&self, account_id: Uuid) -> Result<Vec<Attempt>, Error> {
        let attempts = async {
            let mut tx = db::user_tx(&self.pool, account_id).await?;
            let rows = sqlx::query(
                "SELECT status, COALESCE(review_state, ''), revoked_at IS NOT NULL,
			        COALESCE(last_event_at, updated_at)
			 FROM app.identity_verifications
			 WHERE account_id = $1
			 ORDER BY created_at DESC, id",
            )
            .bind(account_id)
            .fetch_all(&mut *tx)
            .await?;
            let attempts = rows
                .iter()
                .map(|row| {
                    let status: String = row.try_get(0)?;
                    let review: String = row.try_get(1)?;
                    Ok(Attempt {
                        status: Status::parse(&status).ok_or_else(|| {
                            sqlx::Error::Decode("unknown verification status".into())
                        })?,
                        review: ReviewState::parse(&review),
                        revoked: row.try_get(2)?,
                        completed_at: row.try_get(3)?,
                    })
                })
                .collect::<Result<Vec<_>, sqlx::Error>>()?;
            tx.commit().await?;
            Ok(attempts)
        };
        attempts
            .await
            .map_err(context("list verification attempts"))
    }
}

#[async_trait]
impl RedactionMarker for PostgresVerificationStore {
    async fn mark_redacted(&self, id: Uuid) -> Result<(), Error> {
        sqlx::query("SELECT app.mark_identity_verification_redacted($1)")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(context("mark verification redacted"))?;
        Ok(())
    }
}

#[async_trait]
impl RedactionStore for PostgresVerificationStore {
    async fn list_due_for_redaction(
        &self,
        retention_days: i32,
        hold_cap_days: i32,
        batch_size: i32,
    ) -> Result<Vec<DueVerification>, Error> {
        let rows = sqlx::query(
            "SELECT id, account_id FROM app.identity_verifications_due_for_redaction($1, $2, $3)",
        )
        .bind(retention_days)
        .bind(hold_cap_days)
        .bind(batch_size)
        .fetch_all(&self.pool)
        .await
        .map_err(context("list verifications due for redaction"))?;
        rows.iter()
            .map(|row| {
                Ok(DueVerification {
                    id: row.try_get(0)?,
                    account_id: row.try_get(1)?,
                })
            })
            .collect::<Result<_, sqlx::Error>>()
            .map_err(context("scan verification due for redaction"))
    }
}

#[async_trait]
impl PauseApplier for PostgresVerificationStore {
    async fn apply_verification_pauses(
        &self,
        valid_days: i32,
        grace_days: i32,
    ) -> Result<(), Error> {
        sqlx::query("SELECT app.apply_verification_pauses($1, $2)")
            .bind(valid_days)
            .bind(grace_days)
            .execute(&self.pool)
            .await
            .map_err(context("apply verification pauses"))?;
        Ok(())
    }
}

#[async_trait]
impl DeletionStore for PostgresVerificationStore {
    async fn request_deletion(&self, account_id: Uuid) -> Result<Vec<RequestedDeletion>, Error> {
        let requested = async {
            let mut tx = db::user_tx(&self.pool, account_id).await?;
            let rows = sqlx::query("SELECT id, held FROM app.request_identity_data_deletion()")
                .fetch_all(&mut *tx)
                .await?;
            let requested = rows
                .iter()
                .map(|row| {
                    Ok(RequestedDeletion {
                        id: row.try_get(0)?,
                        held: row.try_get(1)?,
                    })
                })
                .collect::<Result<Vec<_>, sqlx::Error>>()?;
            tx.commit().await?;
            Ok(requested)
        };
        requested.await.map_err(context("request ID deletion"))
    }
}
