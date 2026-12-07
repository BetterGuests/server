use async_trait::async_trait;
use chrono::NaiveDate;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::{AGREEMENT_VERSION, AccountFacts, Error, ListingFacts, Store};
use crate::db::{self, Tx};

#[derive(Clone)]
pub struct PostgresStore {
    pool: PgPool,
}

impl PostgresStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    async fn begin(&self, account_id: Uuid) -> Result<Tx, sqlx::Error> {
        db::user_tx(&self.pool, account_id).await
    }

    async fn select_account(&self, account_id: Uuid) -> Result<AccountFacts, sqlx::Error> {
        let mut tx = self.begin(account_id).await?;
        let row = sqlx::query(
            "
			SELECT
				EXISTS (SELECT 1 FROM app.account_identifiers WHERE account_id = $1 AND kind = 'phone'),
				COALESCE((SELECT version FROM app.guest_agreements WHERE account_id = $1 AND version = $2), ''),
				(SELECT count(*) FROM app.bookings WHERE guest_id = $1 AND completed_at IS NOT NULL),
				EXISTS (SELECT 1 FROM app.account_id_requirements WHERE account_id = $1),
				COALESCE(o.shared, false), COALESCE(o.banned, false)
			FROM (SELECT 1) one
			LEFT JOIN app.identifier_overlap($1) o ON true",
        )
        .bind(account_id)
        .bind(AGREEMENT_VERSION)
        .fetch_one(&mut *tx)
        .await?;
        let facts = AccountFacts {
            phone_verified: row.try_get(0)?,
            agreement_version: row.try_get(1)?,
            completed_stays: row.try_get(2)?,
            team_requires_id: row.try_get(3)?,
            shared_identifier: row.try_get(4)?,
            linked_to_ban: row.try_get(5)?,
        };
        tx.commit().await?;
        Ok(facts)
    }

    async fn select_listing(
        &self,
        account_id: Uuid,
        listing_id: Uuid,
    ) -> Result<Option<ListingFacts>, sqlx::Error> {
        let mut tx = self.begin(account_id).await?;
        let row = sqlx::query(
            "
			SELECT require_guest_id, COALESCE(nightly_price_cents, 0), COALESCE(time_zone, 'UTC')
			FROM app.listings WHERE id = $1 AND status = 'published'",
        )
        .bind(listing_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let facts = ListingFacts {
            requires_id: row.try_get(0)?,
            nightly_price_cents: i64::from(row.try_get::<i32, _>(1)?),
            time_zone: row.try_get(2)?,
        };
        tx.commit().await?;
        Ok(Some(facts))
    }

    async fn select_stay_cents(
        &self,
        account_id: Uuid,
        listing_id: Uuid,
        starts_on: NaiveDate,
        ends_on: NaiveDate,
    ) -> Result<i32, sqlx::Error> {
        let mut tx = self.begin(account_id).await?;
        let cents = sqlx::query_scalar(
            "SELECT COALESCE(sum(price_cents), 0)::integer FROM app.stay_night_prices($1, $2::date, $3::date)",
        )
        .bind(listing_id)
        .bind(starts_on)
        .bind(ends_on)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(cents)
    }

    async fn require_admin_over_another(
        &self,
        admin_id: Uuid,
        account_id: Uuid,
    ) -> Result<Tx, Error> {
        let mut tx = self.begin(admin_id).await?;
        let admin: bool = sqlx::query_scalar("SELECT app.is_admin()")
            .fetch_one(&mut *tx)
            .await?;
        if !admin || admin_id == account_id {
            return Err(Error::NotAdmin);
        }
        Ok(tx)
    }
}

fn failed(context: impl Into<String>) -> impl FnOnce(sqlx::Error) -> Error {
    let context = context.into();
    move |error| Error::Database(context, error)
}

#[async_trait]
impl Store for PostgresStore {
    async fn account(&self, account_id: Uuid) -> Result<AccountFacts, Error> {
        self.select_account(account_id)
            .await
            .map_err(failed("read guest facts"))
    }

    async fn listing(&self, account_id: Uuid, listing_id: Uuid) -> Result<ListingFacts, Error> {
        self.select_listing(account_id, listing_id)
            .await
            .map_err(failed("read listing facts"))?
            .ok_or(Error::ListingNotFound)
    }

    async fn stay_cents(
        &self,
        account_id: Uuid,
        listing_id: Uuid,
        starts_on: NaiveDate,
        ends_on: NaiveDate,
    ) -> Result<i64, Error> {
        self.select_stay_cents(account_id, listing_id, starts_on, ends_on)
            .await
            .map(i64::from)
            .map_err(failed("price the stay"))
    }

    async fn add_identifier(&self, account_id: Uuid, kind: &str, hash: &[u8]) -> Result<(), Error> {
        let mut tx = self.begin(account_id).await?;
        if kind == "phone" {
            sqlx::query(
                "DELETE FROM app.account_identifiers WHERE account_id = $1 AND kind = 'phone' AND value_hash <> $2",
            )
            .bind(account_id)
            .bind(hash)
            .execute(&mut *tx)
            .await
            .map_err(failed("replace phone"))?;
        }
        sqlx::query(
            "INSERT INTO app.account_identifiers (account_id, kind, value_hash) VALUES ($1, $2, $3)
				ON CONFLICT DO NOTHING",
        )
        .bind(account_id)
        .bind(kind)
        .bind(hash)
        .execute(&mut *tx)
        .await
        .map_err(failed(format!("record {kind}")))?;
        tx.commit().await?;
        Ok(())
    }

    async fn remove_phone(&self, account_id: Uuid) -> Result<(), Error> {
        let mut tx = self.begin(account_id).await?;
        sqlx::query("DELETE FROM app.account_identifiers WHERE account_id = $1 AND kind = 'phone'")
            .bind(account_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn accept_agreement(&self, account_id: Uuid, version: &str) -> Result<(), Error> {
        let mut tx = self.begin(account_id).await?;
        sqlx::query(
            "INSERT INTO app.guest_agreements (account_id, version) VALUES ($1, $2) ON CONFLICT DO NOTHING",
        )
        .bind(account_id)
        .bind(version)
        .execute(&mut *tx)
        .await
        .map_err(failed("record agreement"))?;
        tx.commit().await?;
        Ok(())
    }

    async fn set_listing_requirement(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        required: bool,
    ) -> Result<(), Error> {
        let mut tx = self.begin(host_id).await?;
        let updated = sqlx::query(
            "UPDATE app.listings SET require_guest_id = $2 WHERE id = $1 AND host_id = app.current_user_id()",
        )
        .bind(listing_id)
        .bind(required)
        .execute(&mut *tx)
        .await
        .map_err(failed("set listing requirement"))?;
        if updated.rows_affected() == 0 {
            return Err(Error::NotListingHost);
        }
        tx.commit().await?;
        Ok(())
    }

    async fn listing_requirement(&self, host_id: Uuid, listing_id: Uuid) -> Result<bool, Error> {
        let mut tx = self.begin(host_id).await?;
        let required = sqlx::query_scalar(
            "SELECT require_guest_id FROM app.listings WHERE id = $1 AND host_id = app.current_user_id()",
        )
        .bind(listing_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::NotListingHost)?;
        tx.commit().await?;
        Ok(required)
    }

    async fn set_team_requirement(
        &self,
        admin_id: Uuid,
        account_id: Uuid,
        required: bool,
        reason: &str,
    ) -> Result<(), Error> {
        let mut tx = self
            .require_admin_over_another(admin_id, account_id)
            .await?;
        let removed = sqlx::query("DELETE FROM app.account_id_requirements WHERE account_id = $1")
            .bind(account_id)
            .execute(&mut *tx)
            .await;
        if !required {
            removed?;
        } else {
            removed.map_err(failed("replace team requirement"))?;
            sqlx::query(
                "INSERT INTO app.account_id_requirements (account_id, reason, required_by) VALUES ($1, $2, $3)",
            )
            .bind(account_id)
            .bind(reason)
            .bind(admin_id)
            .execute(&mut *tx)
            .await
            .map_err(failed("set team requirement"))?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn set_link_clearance(
        &self,
        admin_id: Uuid,
        account_id: Uuid,
        cleared: bool,
        reason: &str,
    ) -> Result<(), Error> {
        let mut tx = self
            .require_admin_over_another(admin_id, account_id)
            .await?;
        sqlx::query("DELETE FROM app.account_link_clearances WHERE account_id = $1")
            .bind(account_id)
            .execute(&mut *tx)
            .await
            .map_err(failed("replace link clearance"))?;
        if cleared {
            sqlx::query(
                "INSERT INTO app.account_link_clearances (account_id, reason, cleared_by) VALUES ($1, $2, $3)",
            )
            .bind(account_id)
            .bind(reason)
            .bind(admin_id)
            .execute(&mut *tx)
            .await
            .map_err(failed("clear links"))?;
        }
        tx.commit().await?;
        Ok(())
    }
}
