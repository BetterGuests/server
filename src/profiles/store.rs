use async_trait::async_trait;
use sqlx::PgPool;
use uuid::Uuid;

use super::{Error, Store};
use crate::db;

pub struct PostgresProfileStore {
    pub(super) pool: PgPool,
}

impl PostgresProfileStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

fn failed(context: &'static str) -> impl Fn(sqlx::Error) -> Error {
    move |error| Error::Database(context, error)
}

#[async_trait]
impl Store for PostgresProfileStore {
    async fn banner_key(&self, user_id: Uuid) -> Result<String, Error> {
        let mut tx = db::user_tx(&self.pool, user_id)
            .await
            .map_err(failed("read banner key"))?;
        let key: Option<String> =
            sqlx::query_scalar("SELECT COALESCE(banner_key, '') FROM app.accounts WHERE id = $1")
                .bind(user_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(failed("read banner key"))?;
        if key.is_some() {
            tx.commit().await.map_err(failed("read banner key"))?;
        }
        Ok(key.unwrap_or_default())
    }

    async fn set_banner_key(&self, user_id: Uuid, key: &str) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, user_id)
            .await
            .map_err(failed("begin transaction"))?;
        sqlx::query("UPDATE app.accounts SET banner_key = NULLIF($2, '') WHERE id = $1")
            .bind(user_id)
            .bind(key)
            .execute(&mut *tx)
            .await
            .map_err(failed("set banner key"))?;
        tx.commit().await.map_err(failed("commit transaction"))
    }
}
