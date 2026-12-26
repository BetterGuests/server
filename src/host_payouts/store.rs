use chrono::{DateTime, Utc};
use sqlx::postgres::PgArguments;
use sqlx::query::Query;
use sqlx::{PgPool, Postgres, Row};
use uuid::Uuid;

use super::{AccountState, Error, Event};
use crate::db;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedAccount {
    pub account_id: String,
    pub state: AccountState,
    pub ready: bool,
    pub stale: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Claim {
    Known(String),
    Won { creation_key: Uuid },
    Taken,
}

#[derive(Clone)]
pub struct PostgresStore {
    pool: PgPool,
}

fn failed(action: &'static str) -> impl FnOnce(sqlx::Error) -> Error {
    move |source| Error::Database { action, source }
}

impl PostgresStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    async fn change_as(
        &self,
        host_id: Uuid,
        action: &'static str,
        query: Query<'_, Postgres, PgArguments>,
    ) -> Result<(), Error> {
        async {
            let mut tx = db::user_tx(&self.pool, host_id).await?;
            query.execute(&mut *tx).await?;
            tx.commit().await
        }
        .await
        .map_err(failed(action))
    }

    pub async fn account(&self, host_id: Uuid) -> Result<Option<SavedAccount>, Error> {
        async {
            let mut tx = db::user_tx(&self.pool, host_id).await?;
            let row = sqlx::query(
                "SELECT account_id, transfers_status, payouts_status, details_needed, ready,
                        coalesce(checked_at < now() - interval '15 seconds', true) AS stale
                 FROM app.host_stripe_accounts WHERE host_id = $1 AND account_id IS NOT NULL",
            )
            .bind(host_id)
            .fetch_optional(&mut *tx)
            .await?;
            tx.commit().await?;
            row.map(|row| {
                Ok(SavedAccount {
                    account_id: row.try_get("account_id")?,
                    state: AccountState {
                        transfers_status: row.try_get("transfers_status")?,
                        payouts_status: row.try_get("payouts_status")?,
                        details_needed: row.try_get("details_needed")?,
                    },
                    ready: row.try_get("ready")?,
                    stale: row.try_get("stale")?,
                })
            })
            .transpose()
        }
        .await
        .map_err(failed("read host Stripe account"))
    }

    pub async fn claim(&self, host_id: Uuid) -> Result<Claim, Error> {
        let (known, creation_key, claimed): (Option<String>, Uuid, bool) = async {
            let mut tx = db::user_tx(&self.pool, host_id).await?;
            let found = sqlx::query_as(
                "SELECT known_account, request_key, claimed FROM app.claim_host_stripe_account()",
            )
            .fetch_one(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(found)
        }
        .await
        .map_err(failed("claim host Stripe account"))?;
        Ok(match known {
            Some(account_id) => Claim::Known(account_id),
            None if claimed => Claim::Won { creation_key },
            None => Claim::Taken,
        })
    }

    pub async fn release(&self, host_id: Uuid, with_new_key: bool) -> Result<(), Error> {
        let query = sqlx::query("SELECT app.release_host_stripe_account($1)").bind(with_new_key);
        self.change_as(host_id, "release host Stripe account", query)
            .await
    }

    pub async fn save_account(&self, host_id: Uuid, account_id: &str) -> Result<(), Error> {
        let query = sqlx::query("SELECT app.save_host_stripe_account($1)").bind(account_id);
        self.change_as(host_id, "save host Stripe account", query)
            .await
    }

    pub async fn read_time(&self, account_id: &str) -> Result<Option<DateTime<Utc>>, Error> {
        sqlx::query_scalar("SELECT app.host_stripe_account_read_time($1)")
            .bind(account_id)
            .fetch_one(&self.pool)
            .await
            .map_err(failed("find host Stripe account"))
    }

    pub async fn record(
        &self,
        account_id: &str,
        state: &AccountState,
        manual_payouts_set: Option<bool>,
        read_at: DateTime<Utc>,
    ) -> Result<(), Error> {
        sqlx::query("SELECT app.record_host_stripe_account($1, $2, $3, $4, $5, $6)")
            .bind(account_id)
            .bind(&state.transfers_status)
            .bind(&state.payouts_status)
            .bind(state.details_needed)
            .bind(manual_payouts_set)
            .bind(read_at)
            .execute(&self.pool)
            .await
            .map_err(failed("record host Stripe account"))?;
        Ok(())
    }

    pub async fn to_recheck(&self, batch_size: i32) -> Result<Vec<String>, Error> {
        sqlx::query_scalar("SELECT due_account FROM app.host_stripe_accounts_to_recheck($1)")
            .bind(batch_size)
            .fetch_all(&self.pool)
            .await
            .map_err(failed("list host Stripe accounts to recheck"))
    }

    pub async fn begin_event(&self, event: &Event) -> Result<bool, Error> {
        sqlx::query_scalar("SELECT app.begin_stripe_event($1, $2, $3)")
            .bind(&event.id)
            .bind(event.feed.as_str())
            .bind(&event.kind)
            .fetch_one(&self.pool)
            .await
            .map_err(failed("save Stripe event"))
    }

    pub async fn finish_event(&self, event_id: &str) -> Result<(), Error> {
        sqlx::query("SELECT app.finish_stripe_event($1)")
            .bind(event_id)
            .execute(&self.pool)
            .await
            .map_err(failed("finish Stripe event"))?;
        Ok(())
    }
}
