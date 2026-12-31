use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::postgres::{PgArguments, PgRow};
use sqlx::query::Query;
use sqlx::{PgConnection, PgPool, Postgres, Row};
use uuid::Uuid;

use super::{Account, Card, CardSetup, Charge, ChargeFor, Error, FailedCharge, SavedCard, Store};
use crate::db;

#[derive(Clone)]
pub struct PostgresStore {
    pub pool: PgPool,
}

impl PostgresStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    async fn change_charge<'q>(
        &self,
        host_id: Uuid,
        action: &'static str,
        query: Query<'q, Postgres, PgArguments>,
    ) -> Result<bool, Error> {
        async {
            let mut tx = db::user_tx(&self.pool, host_id).await?;
            let changed = query.execute(&mut *tx).await?.rows_affected() == 1;
            tx.commit().await?;
            Ok(changed)
        }
        .await
        .map_err(failed(action))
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

fn failed_charge(row: &PgRow) -> Result<FailedCharge, sqlx::Error> {
    Ok(FailedCharge {
        booking_id: row.try_get(0)?,
        host_id: row.try_get(1)?,
    })
}

fn failed_charges(
    action: &'static str,
    rows: Result<Vec<PgRow>, sqlx::Error>,
) -> Result<Vec<FailedCharge>, Error> {
    rows.and_then(|rows| rows.iter().map(failed_charge).collect())
        .map_err(failed(action))
}

fn seconds(age: Duration) -> i32 {
    i32::try_from(age.as_secs()).unwrap_or(i32::MAX)
}

async fn lock_default_card(
    connection: &mut PgConnection,
    host_id: Uuid,
) -> Result<String, sqlx::Error> {
    let default: Option<Option<String>> = sqlx::query_scalar(
        "SELECT payment_method_id FROM app.host_billing_accounts WHERE host_id = $1 FOR UPDATE",
    )
    .bind(host_id)
    .fetch_optional(connection)
    .await?;
    Ok(default.flatten().unwrap_or_default())
}

async fn set_default_card(
    connection: &mut PgConnection,
    host_id: Uuid,
    card_id: Uuid,
) -> Result<bool, sqlx::Error> {
    let updated = sqlx::query(
        "
		UPDATE app.host_billing_accounts a
		SET payment_method_id = c.payment_method_id, card_brand = c.brand, card_last4 = c.last4,
		    card_exp_month = c.exp_month, card_exp_year = c.exp_year, updated_at = now()
		FROM app.host_cards c
		WHERE a.host_id = $1 AND c.host_id = $1 AND c.id = $2",
    )
    .bind(host_id)
    .bind(card_id)
    .execute(connection)
    .await?;
    Ok(updated.rows_affected() == 1)
}

fn charge_from(host_id: Uuid, booking_id: Uuid, row: &PgRow) -> Result<Charge, sqlx::Error> {
    Ok(Charge {
        booking_id,
        host_id,
        base_cents: row.try_get::<i32, _>(0)?.into(),
        amount_cents: row.try_get::<i32, _>(1)?.into(),
        currency: row.try_get(2)?,
        status: row.try_get(3)?,
        payment_intent_id: row.try_get::<Option<String>, _>(4)?.unwrap_or_default(),
        failure_reason: row.try_get::<Option<String>, _>(5)?.unwrap_or_default(),
        attempts: row.try_get::<i32, _>(6)?.into(),
        claimed: row.try_get(7)?,
        created_at: Some(row.try_get::<DateTime<Utc>, _>(8)?),
        updated_at: Some(row.try_get::<DateTime<Utc>, _>(9)?),
    })
}

fn account_from(host_id: Uuid, row: &PgRow) -> Result<Account, sqlx::Error> {
    let text = |index: usize| -> Result<String, sqlx::Error> {
        Ok(row.try_get::<Option<String>, _>(index)?.unwrap_or_default())
    };
    let number = |index: usize| -> Result<i64, sqlx::Error> {
        Ok(row
            .try_get::<Option<i32>, _>(index)?
            .unwrap_or_default()
            .into())
    };
    Ok(Account {
        host_id,
        stripe_customer_id: row.try_get(0)?,
        payment_method_id: text(1)?,
        card: Card {
            brand: text(2)?,
            last4: text(3)?,
            exp_month: number(4)?,
            exp_year: number(5)?,
        },
    })
}

#[async_trait]
impl Store for PostgresStore {
    async fn account(&self, host_id: Uuid) -> Result<Option<Account>, Error> {
        async {
            let mut tx = db::user_tx(&self.pool, host_id).await?;
            let row = sqlx::query(
                "
			SELECT stripe_customer_id, payment_method_id, card_brand, card_last4, card_exp_month, card_exp_year
			FROM app.host_billing_accounts WHERE host_id = $1",
            )
            .bind(host_id)
            .fetch_optional(&mut *tx)
            .await?;
            let Some(row) = row else {
                return Ok(None);
            };
            let account = account_from(host_id, &row)?;
            tx.commit().await?;
            Ok(Some(account))
        }
        .await
        .map_err(failed("select host billing account"))
    }

    async fn save_customer(&self, host_id: Uuid, customer_id: &str) -> Result<Account, Error> {
        async {
            let mut tx = db::user_tx(&self.pool, host_id).await?;
            sqlx::query("INSERT INTO app.accounts (id) VALUES ($1) ON CONFLICT (id) DO NOTHING")
                .bind(host_id)
                .execute(&mut *tx)
                .await?;
            let stripe_customer_id = sqlx::query_scalar(
                "
			INSERT INTO app.host_billing_accounts (host_id, stripe_customer_id) VALUES ($1, $2)
			ON CONFLICT (host_id) DO UPDATE SET host_id = EXCLUDED.host_id
			RETURNING stripe_customer_id",
            )
            .bind(host_id)
            .bind(customer_id)
            .fetch_one(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(Account {
                host_id,
                stripe_customer_id,
                ..Account::default()
            })
        }
        .await
        .map_err(failed("save host billing customer"))
    }

    async fn account_for(
        &self,
        host_id: Uuid,
        purpose: ChargeFor,
    ) -> Result<Option<Account>, Error> {
        let (listing_id, booking_id) = match purpose {
            ChargeFor::Listing(id) => (Some(id), None),
            ChargeFor::Booking(id) => (None, Some(id)),
        };
        async {
            let mut tx = db::user_tx(&self.pool, host_id).await?;
            let row = sqlx::query(
                "
			SELECT a.stripe_customer_id,
			       coalesce(c.payment_method_id, a.payment_method_id), coalesce(c.brand, a.card_brand),
			       coalesce(c.last4, a.card_last4), coalesce(c.exp_month, a.card_exp_month),
			       coalesce(c.exp_year, a.card_exp_year)
			FROM app.host_billing_accounts a
			LEFT JOIN app.listing_cards l ON l.host_id = a.host_id
			     AND l.listing_id = coalesce(
			         $2,
			         (SELECT b.listing_id FROM app.bookings b WHERE b.id = $3),
			         (SELECT s.listing_id FROM app.site_bookings s WHERE s.id = $3)
			     )
			LEFT JOIN app.host_cards c ON c.id = l.card_id
			WHERE a.host_id = $1",
            )
            .bind(host_id)
            .bind(listing_id)
            .bind(booking_id)
            .fetch_optional(&mut *tx)
            .await?;
            let account = row.map(|row| account_from(host_id, &row)).transpose()?;
            tx.commit().await?;
            Ok(account)
        }
        .await
        .map_err(failed("select card to charge"))
    }

    async fn cards(&self, host_id: Uuid) -> Result<Vec<SavedCard>, Error> {
        async {
            let mut tx = db::user_tx(&self.pool, host_id).await?;
            let rows = sqlx::query(
                "
			SELECT c.id, c.brand, c.last4, c.exp_month, c.exp_year,
			       coalesce(c.payment_method_id = a.payment_method_id, false) AS is_default
			FROM app.host_cards c JOIN app.host_billing_accounts a ON a.host_id = c.host_id
			WHERE c.host_id = $1
			ORDER BY is_default DESC, c.created_at, c.id",
            )
            .bind(host_id)
            .fetch_all(&mut *tx)
            .await?;
            tx.commit().await?;
            rows.iter()
                .map(|row| {
                    Ok(SavedCard {
                        id: row.try_get(0)?,
                        card: Card {
                            brand: row.try_get(1)?,
                            last4: row.try_get(2)?,
                            exp_month: row.try_get::<i32, _>(3)?.into(),
                            exp_year: row.try_get::<i32, _>(4)?.into(),
                        },
                        is_default: row.try_get(5)?,
                    })
                })
                .collect::<Result<Vec<_>, sqlx::Error>>()
        }
        .await
        .map_err(failed("select host cards"))
    }

    async fn listing_cards(&self, host_id: Uuid) -> Result<BTreeMap<Uuid, Uuid>, Error> {
        async {
            let mut tx = db::user_tx(&self.pool, host_id).await?;
            let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(
                "SELECT listing_id, card_id FROM app.listing_cards WHERE host_id = $1",
            )
            .bind(host_id)
            .fetch_all(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(rows.into_iter().collect())
        }
        .await
        .map_err(failed("select listing cards"))
    }

    async fn save_card(
        &self,
        host_id: Uuid,
        setup: &CardSetup,
        make_default: bool,
    ) -> Result<Option<String>, Error> {
        const ACTION: &str = "save host card";
        let month = integer(ACTION, setup.card.exp_month)?;
        let year = integer(ACTION, setup.card.exp_year)?;
        async {
            let mut tx = db::user_tx(&self.pool, host_id).await?;
            let default = lock_default_card(&mut tx, host_id).await?;
            let same_card: Option<(Uuid, String)> = sqlx::query_as(
                "
			SELECT id, payment_method_id FROM app.host_cards
			WHERE host_id = $1
			  AND (payment_method_id = $2 OR fingerprint = NULLIF($3, '')
			       OR (fingerprint IS NULL AND $5 <> '' AND brand = $4 AND last4 = $5
			           AND exp_month = $6 AND exp_year = $7))
			ORDER BY payment_method_id = $2 DESC, fingerprint IS NULL, created_at
			LIMIT 1",
            )
            .bind(host_id)
            .bind(&setup.payment_method_id)
            .bind(&setup.fingerprint)
            .bind(&setup.card.brand)
            .bind(&setup.card.last4)
            .bind(month)
            .bind(year)
            .fetch_optional(&mut *tx)
            .await?;
            let (card_id, previous) = same_card.map_or_else(
                || (Uuid::new_v4(), String::new()),
                |(id, method)| (id, method),
            );
            sqlx::query(
                "
			INSERT INTO app.host_cards
			    (id, host_id, payment_method_id, fingerprint, brand, last4, exp_month, exp_year)
			VALUES ($1, $2, $3, NULLIF($4, ''), $5, $6, $7, $8)
			ON CONFLICT (id) DO UPDATE
			SET payment_method_id = EXCLUDED.payment_method_id, fingerprint = EXCLUDED.fingerprint,
			    brand = EXCLUDED.brand, last4 = EXCLUDED.last4, exp_month = EXCLUDED.exp_month,
			    exp_year = EXCLUDED.exp_year, updated_at = now()",
            )
            .bind(card_id)
            .bind(host_id)
            .bind(&setup.payment_method_id)
            .bind(&setup.fingerprint)
            .bind(&setup.card.brand)
            .bind(&setup.card.last4)
            .bind(month)
            .bind(year)
            .execute(&mut *tx)
            .await?;
            if make_default || default.is_empty() || default == previous {
                set_default_card(&mut tx, host_id, card_id).await?;
            }
            tx.commit().await?;
            Ok(Some(previous)
                .filter(|method| !method.is_empty() && *method != setup.payment_method_id))
        }
        .await
        .map_err(failed(ACTION))
    }

    async fn make_default(&self, host_id: Uuid, card_id: Uuid) -> Result<(), Error> {
        const ACTION: &str = "make card the default";
        let mut tx = db::user_tx(&self.pool, host_id)
            .await
            .map_err(failed(ACTION))?;
        lock_default_card(&mut tx, host_id)
            .await
            .map_err(failed(ACTION))?;
        if !set_default_card(&mut tx, host_id, card_id)
            .await
            .map_err(failed(ACTION))?
        {
            return Err(Error::CardNotFound);
        }
        tx.commit().await.map_err(failed(ACTION))
    }

    async fn remove_card(&self, host_id: Uuid, card_id: Uuid) -> Result<String, Error> {
        const ACTION: &str = "remove host card";
        let mut tx = db::user_tx(&self.pool, host_id)
            .await
            .map_err(failed(ACTION))?;
        let default = lock_default_card(&mut tx, host_id)
            .await
            .map_err(failed(ACTION))?;
        let method: String = sqlx::query_scalar(
            "SELECT payment_method_id FROM app.host_cards WHERE host_id = $1 AND id = $2",
        )
        .bind(host_id)
        .bind(card_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(failed(ACTION))?
        .ok_or(Error::CardNotFound)?;
        if method == default {
            return Err(Error::DefaultCard);
        }
        for statement in [
            "DELETE FROM app.listing_cards WHERE host_id = $1 AND card_id = $2",
            "DELETE FROM app.host_cards WHERE host_id = $1 AND id = $2",
        ] {
            sqlx::query(statement)
                .bind(host_id)
                .bind(card_id)
                .execute(&mut *tx)
                .await
                .map_err(failed(ACTION))?;
        }
        tx.commit().await.map_err(failed(ACTION))?;
        Ok(method)
    }

    async fn choose_listing_card(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        card_id: Option<Uuid>,
    ) -> Result<(), Error> {
        const ACTION: &str = "choose listing card";
        let mut tx = db::user_tx(&self.pool, host_id)
            .await
            .map_err(failed(ACTION))?;
        lock_default_card(&mut tx, host_id)
            .await
            .map_err(failed(ACTION))?;
        let (owns_listing, owns_card): (bool, bool) = sqlx::query_as(
            "
			SELECT EXISTS (SELECT 1 FROM app.listings WHERE id = $2 AND host_id = $1),
			       $3::uuid IS NULL OR EXISTS (SELECT 1 FROM app.host_cards WHERE id = $3 AND host_id = $1)",
        )
        .bind(host_id)
        .bind(listing_id)
        .bind(card_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(failed(ACTION))?;
        if !owns_listing {
            return Err(Error::ListingNotFound);
        }
        if !owns_card {
            return Err(Error::CardNotFound);
        }
        let change = match card_id {
            Some(card_id) => sqlx::query(
                "
			INSERT INTO app.listing_cards (listing_id, host_id, card_id) VALUES ($2, $1, $3)
			ON CONFLICT (listing_id) DO UPDATE SET card_id = EXCLUDED.card_id, updated_at = now()",
            )
            .bind(host_id)
            .bind(listing_id)
            .bind(card_id),
            None => {
                sqlx::query("DELETE FROM app.listing_cards WHERE host_id = $1 AND listing_id = $2")
                    .bind(host_id)
                    .bind(listing_id)
            }
        };
        change.execute(&mut *tx).await.map_err(failed(ACTION))?;
        tx.commit().await.map_err(failed(ACTION))
    }

    async fn charge(&self, host_id: Uuid, booking_id: Uuid) -> Result<Option<Charge>, Error> {
        async {
            let mut tx = db::user_tx(&self.pool, host_id).await?;
            let row = sqlx::query(
                "
			SELECT base_cents, amount_cents, currency, status, payment_intent_id, failure_reason, attempts,
			       coalesce(claimed_at > now() - interval '5 minutes', false), created_at, updated_at
			FROM app.host_fee_charges WHERE booking_id = $1",
            )
            .bind(booking_id)
            .fetch_optional(&mut *tx)
            .await?;
            let Some(row) = row else {
                return Ok(None);
            };
            let charge = charge_from(host_id, booking_id, &row)?;
            tx.commit().await?;
            Ok(Some(charge))
        }
        .await
        .map_err(failed("select host fee charge"))
    }

    async fn claim_charge(&self, charge: &Charge) -> Result<bool, Error> {
        const ACTION: &str = "claim host fee";
        let query = sqlx::query(
            "
		INSERT INTO app.host_fee_charges AS c
		    (booking_id, host_id, base_cents, amount_cents, currency, status, attempts, claimed_at)
		SELECT $1, $2, $3, $4, $5, 'failed', $6, now()
		WHERE NOT EXISTS (SELECT 1 FROM app.bookings b WHERE b.id = $1 AND (b.status = 'cancelled' OR b.pays_here))
		ON CONFLICT (booking_id) DO UPDATE
		SET attempts = EXCLUDED.attempts, amount_cents = EXCLUDED.amount_cents, claimed_at = now(), updated_at = now()
		WHERE c.status = 'failed' AND c.attempts = EXCLUDED.attempts - 1
		  AND (c.claimed_at IS NULL OR c.claimed_at < now() - interval '5 minutes')",
        )
        .bind(charge.booking_id)
        .bind(charge.host_id)
        .bind(integer(ACTION, charge.base_cents)?)
        .bind(integer(ACTION, charge.amount_cents)?)
        .bind(&charge.currency)
        .bind(integer(ACTION, charge.attempts)?);
        self.change_charge(charge.host_id, ACTION, query).await
    }

    async fn settle_charge(&self, charge: &Charge) -> Result<bool, Error> {
        const ACTION: &str = "settle host fee";
        let query = sqlx::query(
            "
		UPDATE app.host_fee_charges
		SET status = $3, payment_intent_id = NULLIF($4, ''), failure_reason = NULLIF($5, ''),
		    claimed_at = NULL, updated_at = now()
		WHERE booking_id = $1 AND status = 'failed' AND attempts = $2",
        )
        .bind(charge.booking_id)
        .bind(integer(ACTION, charge.attempts)?)
        .bind(&charge.status)
        .bind(&charge.payment_intent_id)
        .bind(&charge.failure_reason);
        self.change_charge(charge.host_id, ACTION, query).await
    }

    async fn mark_reversed(&self, charge: &Charge) -> Result<bool, Error> {
        let query = sqlx::query(
            "
		UPDATE app.host_fee_charges
		SET status = 'reversed', refund_due = true, updated_at = now()
		WHERE booking_id = $1 AND status = $2 AND coalesce(payment_intent_id, '') = $3",
        )
        .bind(charge.booking_id)
        .bind(&charge.status)
        .bind(&charge.payment_intent_id);
        self.change_charge(charge.host_id, "reverse host fee", query)
            .await
    }

    async fn finish_refund(&self, charge: &Charge) -> Result<(), Error> {
        let query = sqlx::query(
            "
		UPDATE app.host_fee_charges
		SET refund_due = false, claimed_at = NULL, updated_at = now()
		WHERE booking_id = $1 AND status = 'reversed'",
        )
        .bind(charge.booking_id);
        self.change_charge(charge.host_id, "finish host fee refund", query)
            .await?;
        Ok(())
    }

    async fn due_refunds(&self, limit: i64, min_age: Duration) -> Result<Vec<FailedCharge>, Error> {
        const ACTION: &str = "query due host fee refunds";
        let rows = sqlx::query("SELECT booking_id, host_id FROM app.due_host_fee_refunds($1, $2)")
            .bind(integer(ACTION, limit)?)
            .bind(seconds(min_age))
            .fetch_all(&self.pool)
            .await;
        failed_charges(ACTION, rows)
    }

    async fn on_hold(&self, host_id: Uuid) -> Result<bool, Error> {
        sqlx::query_scalar("SELECT app.host_billing_on_hold($1)")
            .bind(host_id)
            .fetch_one(&self.pool)
            .await
            .map_err(failed("check host billing hold"))
    }

    async fn failed_charges(
        &self,
        limit: i64,
        min_age: Duration,
        only_host: Option<Uuid>,
    ) -> Result<Vec<FailedCharge>, Error> {
        const ACTION: &str = "query failed host fees";
        let rows =
            sqlx::query("SELECT booking_id, host_id FROM app.failed_host_fee_charges($1, $2, $3)")
                .bind(integer(ACTION, limit)?)
                .bind(seconds(min_age))
                .bind(only_host.filter(|host| !host.is_nil()))
                .fetch_all(&self.pool)
                .await;
        failed_charges(ACTION, rows)
    }
}
