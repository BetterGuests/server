use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use super::{Error, Request, Store};
use crate::db;
use crate::verification::insert_pass;

const OPEN_LIMIT: i64 = 200;

pub struct PostgresManualIdStore {
    pool: PgPool,
}

impl PostgresManualIdStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

fn context(message: &'static str) -> impl Fn(sqlx::Error) -> Error {
    move |error| Error::Database(message, error)
}

#[async_trait]
impl Store for PostgresManualIdStore {
    async fn request(
        &self,
        account_id: Uuid,
        issuer: &str,
        at: DateTime<Utc>,
    ) -> Result<(), Error> {
        let outer = context("request manual ID check");
        let mut tx = db::user_tx(&self.pool, account_id).await.map_err(&outer)?;
        sqlx::query("INSERT INTO app.accounts (id) VALUES ($1) ON CONFLICT (id) DO NOTHING")
            .bind(account_id)
            .execute(&mut *tx)
            .await
            .map_err(context("request manual ID check: ensure account"))?;
        sqlx::query(
            "INSERT INTO app.manual_id_checks (account_id, issuer, requested_at) VALUES ($1, $2, $3)
			 ON CONFLICT (account_id) DO NOTHING",
        )
        .bind(account_id)
        .bind(issuer)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(&outer)?;
        tx.commit().await.map_err(&outer)
    }

    async fn open(&self, admin_id: Uuid) -> Result<Vec<Request>, Error> {
        let open = async {
            let mut tx = db::user_tx(&self.pool, admin_id).await?;
            let rows: Vec<(Uuid, String, String, DateTime<Utc>)> = sqlx::query_as(
                "SELECT m.account_id, COALESCE(n.display_name, ''), m.issuer, m.requested_at
			 FROM app.manual_id_checks m
			 LEFT JOIN app.account_names n ON n.account_id = m.account_id
			 WHERE m.verified_at IS NULL
			 ORDER BY m.requested_at, m.account_id
			 LIMIT $1",
            )
            .bind(OPEN_LIMIT)
            .fetch_all(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(rows
                .into_iter()
                .map(|(account_id, name, issuer, requested_at)| Request {
                    account_id,
                    name,
                    email: String::new(),
                    issuer,
                    requested_at,
                })
                .collect())
        };
        open.await.map_err(context("list manual ID checks"))
    }

    async fn verify(
        &self,
        admin_id: Uuid,
        account_id: Uuid,
        reference: &str,
        at: DateTime<Utc>,
    ) -> Result<(), Error> {
        let outer = context("close manual ID check");
        let mut tx = db::user_tx(&self.pool, admin_id).await.map_err(&outer)?;
        let updated = sqlx::query(
            "UPDATE app.manual_id_checks SET verified_by = $2, verified_at = $3
			 WHERE account_id = $1 AND verified_at IS NULL",
        )
        .bind(account_id)
        .bind(admin_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(&outer)?;
        if updated.rows_affected() == 0 {
            return Err(Error::NotFound);
        }
        sqlx::query("SELECT set_config('app.user_id', $1, true)")
            .bind(account_id.to_string())
            .execute(&mut *tx)
            .await
            .map_err(&outer)?;
        insert_pass(&mut tx, account_id, reference, at)
            .await
            .map_err(|error| Error::RecordPass(error.into()))?;
        tx.commit().await.map_err(&outer)
    }
}
