use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::{Boost, DueBoost, Error, ListingState, Store, tier_by_level};
use crate::db;

const UNIQUE_VIOLATION_CODE: &str = "23505";

macro_rules! boost_columns {
    () => {
        "id, listing_id, host_id, tier, price_cents, currency, status, auto_renew,
	starts_at, ends_at, periods_paid, coalesce(payment_intent_id, '')"
    };
}

#[derive(Clone)]
pub struct PostgresStore {
    pub pool: PgPool,
}

impl PostgresStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

fn failed(action: &'static str) -> impl FnOnce(sqlx::Error) -> Error {
    move |source| Error::Database { action, source }
}

fn integer(action: &'static str, value: i64) -> Result<i32, Error> {
    i32::try_from(value).map_err(|error| Error::Database {
        action,
        source: sqlx::Error::Encode(Box::new(error)),
    })
}

fn scan_boost(row: &PgRow) -> Result<Boost, sqlx::Error> {
    let tier_level = i64::from(row.try_get::<i32, _>(3)?);
    Ok(Boost {
        id: row.try_get(0)?,
        listing_id: row.try_get(1)?,
        host_id: row.try_get(2)?,
        tier: tier_by_level(tier_level)
            .map(|tier| tier.key.to_owned())
            .unwrap_or_default(),
        tier_level,
        price_cents: row.try_get::<i32, _>(4)?.into(),
        currency: row.try_get(5)?,
        status: row.try_get(6)?,
        auto_renew: row.try_get(7)?,
        starts_at: row.try_get(8)?,
        ends_at: row.try_get(9)?,
        periods_paid: row.try_get::<i32, _>(10)?.into(),
        payment_intent_id: row.try_get(11)?,
    })
}

#[async_trait]
impl Store for PostgresStore {
    async fn listing(&self, host_id: Uuid, listing_id: Uuid) -> Result<ListingState, Error> {
        let state = async {
            let mut tx = db::user_tx(&self.pool, host_id).await?;
            let row = sqlx::query(
                "
			SELECT host_id, status = 'published' AND archived_at IS NULL AND NOT app.listing_taken_down(id)
			FROM app.listings WHERE id = $1",
            )
            .bind(listing_id)
            .fetch_optional(&mut *tx)
            .await?;
            let Some(row) = row else {
                return Ok(None);
            };
            let state = ListingState {
                host_id: row.try_get(0)?,
                published: row.try_get(1)?,
            };
            tx.commit().await?;
            Ok(Some(state))
        }
        .await
        .map_err(failed("select boost listing"))?;
        state.ok_or(Error::ListingMissing)
    }

    async fn create(&self, boost: &Boost) -> Result<(), Error> {
        const ACTION: &str = "insert listing boost";
        let tier = integer(ACTION, boost.tier_level)?;
        let price = integer(ACTION, boost.price_cents)?;
        let periods = integer(ACTION, boost.periods_paid)?;
        let inserted = async {
            let mut tx = db::user_tx(&self.pool, boost.host_id).await?;
            sqlx::query(
                "
			INSERT INTO app.listing_boosts
			  (id, listing_id, host_id, tier, price_cents, currency, status, auto_renew, starts_at, ends_at, payment_intent_id, periods_paid)
			VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
            )
            .bind(boost.id)
            .bind(boost.listing_id)
            .bind(boost.host_id)
            .bind(tier)
            .bind(price)
            .bind(&boost.currency)
            .bind(&boost.status)
            .bind(boost.auto_renew)
            .bind(boost.starts_at)
            .bind(boost.ends_at)
            .bind(&boost.payment_intent_id)
            .bind(periods)
            .execute(&mut *tx)
            .await?;
            tx.commit().await
        }
        .await;
        inserted.map_err(|error: sqlx::Error| {
            if db::error_code(&error).as_deref() == Some(UNIQUE_VIOLATION_CODE) {
                Error::AlreadyBoosted
            } else {
                failed(ACTION)(error)
            }
        })
    }

    async fn active_for_host(
        &self,
        host_id: Uuid,
        now: DateTime<Utc>,
    ) -> Result<Vec<Boost>, Error> {
        async {
            let mut tx = db::user_tx(&self.pool, host_id).await?;
            let rows = sqlx::query(concat!(
                "
			SELECT ",
                boost_columns!(),
                " FROM app.listing_boosts
			WHERE host_id = $1 AND status = 'active' AND ends_at > $2
			ORDER BY ends_at"
            ))
            .bind(host_id)
            .bind(now)
            .fetch_all(&mut *tx)
            .await?;
            let found = rows.iter().map(scan_boost).collect::<Result<_, _>>()?;
            tx.commit().await?;
            Ok(found)
        }
        .await
        .map_err(failed("select host boosts"))
    }

    async fn get(&self, host_id: Uuid, boost_id: Uuid) -> Result<Option<Boost>, Error> {
        async {
            let mut tx = db::user_tx(&self.pool, host_id).await?;
            let row = sqlx::query(concat!(
                "SELECT ",
                boost_columns!(),
                " FROM app.listing_boosts WHERE id = $1"
            ))
            .bind(boost_id)
            .fetch_optional(&mut *tx)
            .await?;
            let Some(row) = row else {
                return Ok(None);
            };
            let boost = scan_boost(&row)?;
            tx.commit().await?;
            Ok(Some(boost))
        }
        .await
        .map_err(failed("select boost"))
    }

    async fn set_auto_renew(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        auto_renew: bool,
        now: DateTime<Utc>,
    ) -> Result<Boost, Error> {
        let updated = async {
            let mut tx = db::user_tx(&self.pool, host_id).await?;
            let row = sqlx::query(concat!(
                "
			UPDATE app.listing_boosts SET auto_renew = $3, updated_at = now()
			WHERE listing_id = $1 AND host_id = $2 AND status = 'active' AND ends_at > $4
			RETURNING ",
                boost_columns!()
            ))
            .bind(listing_id)
            .bind(host_id)
            .bind(auto_renew)
            .bind(now)
            .fetch_optional(&mut *tx)
            .await?;
            let Some(row) = row else {
                return Ok(None);
            };
            let boost = scan_boost(&row)?;
            tx.commit().await?;
            Ok(Some(boost))
        }
        .await
        .map_err(failed("update boost renewal"))?;
        updated.ok_or(Error::NoBoost)
    }

    async fn extend(
        &self,
        boost: &Boost,
        ends_at: DateTime<Utc>,
        payment_intent_id: &str,
    ) -> Result<(), Error> {
        const ACTION: &str = "extend boost";
        let periods = integer(ACTION, boost.periods_paid)?;
        async {
            let mut tx = db::user_tx(&self.pool, boost.host_id).await?;
            sqlx::query(
                "
			UPDATE app.listing_boosts
			SET ends_at = $2, payment_intent_id = $3, periods_paid = periods_paid + 1, updated_at = now()
			WHERE id = $1 AND status = 'active' AND periods_paid = $4",
            )
            .bind(boost.id)
            .bind(ends_at)
            .bind(payment_intent_id)
            .bind(periods)
            .execute(&mut *tx)
            .await?;
            tx.commit().await
        }
        .await
        .map_err(failed(ACTION))
    }

    async fn end(&self, boost: &Boost) -> Result<(), Error> {
        const ACTION: &str = "end boost";
        let periods = integer(ACTION, boost.periods_paid)?;
        async {
            let mut tx = db::user_tx(&self.pool, boost.host_id).await?;
            sqlx::query(
                "
			UPDATE app.listing_boosts SET status = 'ended', updated_at = now()
			WHERE id = $1 AND status = 'active' AND periods_paid = $2",
            )
            .bind(boost.id)
            .bind(periods)
            .execute(&mut *tx)
            .await?;
            tx.commit().await
        }
        .await
        .map_err(failed(ACTION))
    }

    async fn due(&self, limit: i64) -> Result<Vec<DueBoost>, Error> {
        const ACTION: &str = "select due boosts";
        let limit = integer(ACTION, limit)?;
        async {
            let mut tx = db::public_tx(&self.pool).await?;
            let rows = sqlx::query("SELECT boost_id, host_id FROM app.due_listing_boosts($1)")
                .bind(limit)
                .fetch_all(&mut *tx)
                .await?;
            let due = rows
                .iter()
                .map(|row| {
                    Ok(DueBoost {
                        id: row.try_get(0)?,
                        host_id: row.try_get(1)?,
                    })
                })
                .collect::<Result<_, sqlx::Error>>()?;
            tx.commit().await?;
            Ok(due)
        }
        .await
        .map_err(failed(ACTION))
    }
}
