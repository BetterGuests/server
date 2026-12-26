use chrono::{DateTime, Utc};
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::steps::{Standing, host_sees};
use super::{Error, HostPayout, PayoutStatus, WaitingFor};
use crate::db;
use crate::guest_payments::{Held, failed, leased};

const CURRENCY: &str = "usd";
const MOST_SHOWN: i64 = 100;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claim {
    pub status: PayoutStatus,
    pub host_id: Uuid,
    pub account_id: String,
    pub intent_id: Option<String>,
    pub amount_cents: i64,
    pub guest_paid_at: Option<DateTime<Utc>>,
    pub is_due: bool,
    pub hold: String,
    pub payout_id: Option<String>,
    pub failed_payout_id: Option<String>,
    pub failed_bank_id: Option<String>,
    pub sending_too_long: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Claimed {
    NoPayout,
    Busy,
    Yes(Box<Claim>),
}

#[derive(Clone)]
pub struct PostgresStore {
    pool: PgPool,
}

fn unknown(value: &str) -> sqlx::Error {
    sqlx::Error::Decode(format!("unknown payout state {value:?}").into())
}

fn status_in(row: &PgRow, column: &str) -> Result<PayoutStatus, sqlx::Error> {
    let status: String = row.try_get(column)?;
    PayoutStatus::parse(&status).ok_or_else(|| unknown(&status))
}

fn claim_from(row: &PgRow) -> Result<Claimed, sqlx::Error> {
    let outcome: String = row.try_get("outcome")?;
    if outcome == "busy" {
        return Ok(Claimed::Busy);
    }
    Ok(Claimed::Yes(Box::new(Claim {
        status: status_in(row, "payout_status")?,
        host_id: row.try_get("host_id")?,
        account_id: row.try_get("destination_account")?,
        intent_id: row.try_get("payment_intent_id")?,
        amount_cents: row.try_get::<i32, _>("amount_cents")?.into(),
        guest_paid_at: row.try_get("guest_paid_at")?,
        is_due: row.try_get("is_due")?,
        hold: row.try_get("hold")?,
        payout_id: row.try_get("payout_id")?,
        failed_payout_id: row.try_get("failed_payout_id")?,
        failed_bank_id: row.try_get("failed_bank_id")?,
        sending_too_long: row.try_get("sending_too_long")?,
    })))
}

fn host_payout_from(row: &PgRow, payouts_on: bool) -> Result<HostPayout, sqlx::Error> {
    let waiting_for = row
        .try_get::<Option<String>, _>("waiting_for")?
        .map(|reason| WaitingFor::parse(&reason).ok_or_else(|| unknown(&reason)))
        .transpose()?;
    let due_at = row.try_get("due_at")?;
    let standing = Standing {
        status: status_in(row, "status")?,
        hold: row.try_get("hold")?,
        waiting_for,
        bank_refused: row.try_get("bank_refused")?,
        due_at,
        payouts_on,
    };
    Ok(HostPayout {
        booking_id: row.try_get("booking_id")?,
        listing_title: row.try_get("title")?,
        starts_on: row.try_get("starts_on")?,
        ends_on: row.try_get("ends_on")?,
        time_zone: row.try_get("time_zone")?,
        stay_cents: row.try_get::<i32, _>("stay_cents")?.into(),
        fee_cents: row.try_get::<i32, _>("fee_cents")?.into(),
        payout_cents: row.try_get::<i32, _>("payout_cents")?.into(),
        currency: CURRENCY,
        state: host_sees(&standing, row.try_get("read_at")?),
        due_at,
        sent_at: row.try_get("sent_at")?,
        paid_at: row.try_get("paid_at")?,
    })
}

impl PostgresStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub async fn payouts(
        &self,
        host_id: Uuid,
        booking_id: Option<Uuid>,
        payouts_on: bool,
    ) -> Result<Vec<HostPayout>, Error> {
        async {
            let mut tx = db::user_tx(&self.pool, host_id).await?;
            let rows = sqlx::query(
                "SELECT p.booking_id, l.title, b.starts_on, b.ends_on, l.time_zone,
                        y.amount_cents AS stay_cents, y.fee_cents, p.amount_cents AS payout_cents,
                        p.status, p.waiting_for, p.failed_bank_id IS NOT NULL AS bank_refused,
                        app.stay_payout_hold(p.booking_id) AS hold,
                        app.stay_payout_due_at(p.booking_id) AS due_at,
                        p.sent_at, p.paid_at, now() AS read_at
                 FROM app.stay_payouts p
                 JOIN app.guest_payments y ON y.booking_id = p.booking_id
                 JOIN app.bookings b ON b.id = p.booking_id
                 JOIN app.listings l ON l.id = b.listing_id
                 WHERE p.host_id = $1 AND ($2::uuid IS NULL OR p.booking_id = $2)
                   AND y.full_refund_due_at IS NULL
                 ORDER BY p.status = 'paid', p.paid_at DESC, due_at, p.booking_id
                 LIMIT $3",
            )
            .bind(host_id)
            .bind(booking_id)
            .bind(MOST_SHOWN)
            .fetch_all(&mut *tx)
            .await?;
            tx.commit().await?;
            rows.iter()
                .map(|row| host_payout_from(row, payouts_on))
                .collect::<Result<Vec<_>, sqlx::Error>>()
        }
        .await
        .map_err(failed("read host payouts"))
    }

    pub async fn claim(&self, held: Held) -> Result<Claimed, Error> {
        async {
            leased("SELECT * FROM app.claim_stay_payout($1, $2)", held)
                .fetch_optional(&self.pool)
                .await?
                .as_ref()
                .map_or(Ok(Claimed::NoPayout), claim_from)
        }
        .await
        .map_err(failed("claim payout"))
    }

    pub async fn free(&self, held: Held, problem: &str) -> Result<(), Error> {
        leased("SELECT app.free_stay_payout($1, $2, $3)", held)
            .bind(problem)
            .execute(&self.pool)
            .await
            .map_err(failed("free payout"))?;
        Ok(())
    }

    pub async fn begin(&self, held: Held, bank_id: &str) -> Result<String, Error> {
        leased("SELECT app.begin_stay_payout($1, $2, $3)", held)
            .bind(bank_id)
            .fetch_one(&self.pool)
            .await
            .and_then(|row| row.try_get(0))
            .map_err(failed("begin payout"))
    }

    pub async fn keep_waiting(
        &self,
        held: Held,
        reason: Option<WaitingFor>,
        refused: bool,
    ) -> Result<(), Error> {
        leased("SELECT app.keep_stay_payout_waiting($1, $2, $3, $4)", held)
            .bind(reason.map_or("", WaitingFor::as_str))
            .bind(refused)
            .execute(&self.pool)
            .await
            .map_err(failed("keep payout waiting"))?;
        Ok(())
    }

    pub async fn record_sent(&self, held: Held, payout_id: &str) -> Result<(), Error> {
        leased("SELECT app.record_stay_payout_sent($1, $2, $3)", held)
            .bind(payout_id)
            .execute(&self.pool)
            .await
            .map_err(failed("record payout sent"))?;
        Ok(())
    }

    pub async fn record_paid(&self, held: Held) -> Result<(), Error> {
        leased("SELECT app.record_stay_payout_paid($1, $2)", held)
            .execute(&self.pool)
            .await
            .map_err(failed("record payout paid"))?;
        Ok(())
    }

    pub async fn record_failed(
        &self,
        held: Held,
        payout_id: &str,
        bank_id: &str,
        code: &str,
    ) -> Result<(), Error> {
        leased(
            "SELECT app.record_stay_payout_failed($1, $2, $3, $4, $5)",
            held,
        )
        .bind(payout_id)
        .bind(bank_id)
        .bind(code)
        .execute(&self.pool)
        .await
        .map_err(failed("record payout failed"))?;
        Ok(())
    }

    pub async fn due(&self, batch_size: i32) -> Result<Vec<Uuid>, Error> {
        sqlx::query_scalar("SELECT due_booking FROM app.stay_payouts_due($1)")
            .bind(batch_size)
            .fetch_all(&self.pool)
            .await
            .map_err(failed("list payouts to work on"))
    }

    pub async fn booking_of(&self, payout_id: &str) -> Result<Option<Uuid>, Error> {
        sqlx::query_scalar("SELECT app.stay_payout_booking($1)")
            .bind(payout_id)
            .fetch_one(&self.pool)
            .await
            .map_err(failed("find the payout in an event"))
    }
}
