use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use super::{Connection, ConnectionBook, ConnectionRecorder, Error, ProviderName};
use crate::db;
use crate::listings::{BoxError, HostPms};

#[derive(Clone)]
pub struct PostgresConnectionStore {
    pub pool: PgPool,
}

impl PostgresConnectionStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

fn failed(context: &'static str) -> impl FnOnce(sqlx::Error) -> Error {
    move |error| Error::Context(context.to_owned(), Box::new(Error::Other(error.into())))
}

#[async_trait]
impl ConnectionRecorder for PostgresConnectionStore {
    async fn record(&self, host_id: Uuid, provider: &ProviderName) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, host_id)
            .await
            .map_err(|error| Error::Other(error.into()))?;
        sqlx::query("INSERT INTO app.accounts (id) VALUES ($1) ON CONFLICT (id) DO NOTHING")
            .bind(host_id)
            .execute(&mut *tx)
            .await
            .map_err(failed("ensure host account"))?;
        sqlx::query(
            "
			INSERT INTO app.host_pms_connections (host_id, provider) VALUES ($1, $2)
			ON CONFLICT (host_id, provider) DO NOTHING",
        )
        .bind(host_id)
        .bind(provider.as_str())
        .execute(&mut *tx)
        .await
        .map_err(failed("record property system connection"))?;
        tx.commit()
            .await
            .map_err(|error| Error::Other(error.into()))
    }

    async fn imported(&self, host_id: Uuid, provider: &ProviderName) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, host_id)
            .await
            .map_err(|error| Error::Other(error.into()))?;
        sqlx::query(
            "
			UPDATE app.host_pms_connections SET last_imported_at = now()
			WHERE host_id = $1 AND provider = $2",
        )
        .bind(host_id)
        .bind(provider.as_str())
        .execute(&mut *tx)
        .await
        .map_err(failed("record property system import"))?;
        tx.commit()
            .await
            .map_err(|error| Error::Other(error.into()))
    }
}

#[async_trait]
impl ConnectionBook for PostgresConnectionStore {
    async fn list(&self, host_id: Uuid) -> Result<Vec<Connection>, Error> {
        let mut tx = db::user_tx(&self.pool, host_id)
            .await
            .map_err(|error| Error::Other(error.into()))?;
        let rows: Vec<(String, DateTime<Utc>, Option<DateTime<Utc>>)> = sqlx::query_as(
            "
			SELECT provider, connected_at, last_imported_at
			FROM app.host_pms_connections
			WHERE host_id = $1
			ORDER BY connected_at, provider",
        )
        .bind(host_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(failed("list property system connections"))?;
        tx.commit()
            .await
            .map_err(|error| Error::Other(error.into()))?;
        Ok(rows
            .into_iter()
            .map(|(provider, connected_at, last_imported_at)| Connection {
                provider,
                connected_at,
                last_imported_at,
            })
            .collect())
    }

    async fn forget(&self, host_id: Uuid, provider: &ProviderName) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, host_id)
            .await
            .map_err(|error| Error::Other(error.into()))?;
        sqlx::query("DELETE FROM app.host_pms_connections WHERE host_id = $1 AND provider = $2")
            .bind(host_id)
            .bind(provider.as_str())
            .execute(&mut *tx)
            .await
            .map_err(failed("forget property system connection"))?;
        tx.commit()
            .await
            .map_err(|error| Error::Other(error.into()))
    }
}

#[async_trait]
impl HostPms for PostgresConnectionStore {
    async fn connected(&self, host_id: Uuid) -> Result<bool, BoxError> {
        let checked = async {
            let mut tx = db::user_tx(&self.pool, host_id).await?;
            let connected: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM app.host_pms_connections WHERE host_id = $1)",
            )
            .bind(host_id)
            .fetch_one(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok::<_, sqlx::Error>(connected)
        };
        checked
            .await
            .map_err(|error| failed("check property system connection")(error).into())
    }
}
