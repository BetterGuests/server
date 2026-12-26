use chrono::{DateTime, Utc};
use sqlx::postgres::PgArguments;
use sqlx::query::Query;
use sqlx::{PgPool, Postgres, Row};
use uuid::Uuid;

use super::{Checkout, Error, PaymentStatus};
use crate::bookings::Status;
use crate::db;

const MOVED_ON_SQLSTATE: &str = "BG002";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claim {
    pub booking: Status,
    pub payment: PaymentStatus,
    pub session_id: Option<String>,
    pub intent_id: Option<String>,
    pub out_of_time: bool,
    pub guest_id: Uuid,
    pub host_id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Claimed {
    NoPayment,
    Closed,
    Busy,
    Yes(Claim),
}

#[derive(Debug, Clone, Copy)]
pub struct Held {
    pub booking_id: Uuid,
    pub lease: Uuid,
}

#[derive(Clone)]
pub struct PostgresStore {
    pool: PgPool,
}

pub(crate) fn failed(action: &'static str) -> impl FnOnce(sqlx::Error) -> Error {
    move |source| match db::error_code(&source).as_deref() {
        Some(MOVED_ON_SQLSTATE) => Error::MovedOn,
        _ => Error::Database { action, source },
    }
}

fn unknown(value: &str) -> sqlx::Error {
    sqlx::Error::Decode(format!("unknown status {value:?}").into())
}

pub(crate) fn leased(statement: &'static str, held: Held) -> Query<'static, Postgres, PgArguments> {
    sqlx::query(statement)
        .bind(held.booking_id)
        .bind(held.lease)
}

impl PostgresStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    async fn change(
        &self,
        action: &'static str,
        query: Query<'_, Postgres, PgArguments>,
    ) -> Result<(), Error> {
        query.execute(&self.pool).await.map_err(failed(action))?;
        Ok(())
    }

    pub async fn paid_place_host(&self, listing_id: Uuid) -> Result<Option<Uuid>, Error> {
        sqlx::query_scalar("SELECT app.paid_place_host($1)")
            .bind(listing_id)
            .fetch_one(&self.pool)
            .await
            .map_err(failed("check whether the place takes payment"))
    }

    pub async fn checkout(&self, guest_id: Uuid, booking_id: Uuid) -> Result<Checkout, Error> {
        async {
            let mut tx = db::user_tx(&self.pool, guest_id).await?;
            let row = sqlx::query(
                "SELECT p.amount_cents, p.fee_cents, p.destination_account,
                        l.title || ', ' || to_char(b.starts_on, 'FMMon FMDD') || ' to '
                            || to_char(b.ends_on, 'FMMon FMDD, YYYY') AS description
                 FROM app.guest_payments p
                 JOIN app.bookings b ON b.id = p.booking_id
                 JOIN app.listings l ON l.id = b.listing_id
                 WHERE p.booking_id = $1 AND p.guest_id = $2 AND p.status = 'awaiting_card'",
            )
            .bind(booking_id)
            .bind(guest_id)
            .fetch_one(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(Checkout {
                booking_id,
                amount_cents: row.try_get::<i32, _>("amount_cents")?.into(),
                fee_cents: row.try_get::<i32, _>("fee_cents")?.into(),
                destination_account: row.try_get("destination_account")?,
                description: row.try_get("description")?,
            })
        }
        .await
        .map_err(failed("read the new payment"))
    }

    pub async fn open_session(
        &self,
        guest_id: Uuid,
        booking_id: Uuid,
    ) -> Result<Option<String>, Error> {
        async {
            let mut tx = db::user_tx(&self.pool, guest_id).await?;
            let session: Option<Option<String>> = sqlx::query_scalar(
                "SELECT checkout_session_id FROM app.guest_payments
                 WHERE booking_id = $1 AND guest_id = $2 AND status = 'awaiting_card'",
            )
            .bind(booking_id)
            .bind(guest_id)
            .fetch_optional(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(session.flatten())
        }
        .await
        .map_err(failed("find the open checkout"))
    }

    pub async fn looked_at_just_now(
        &self,
        guest_id: Uuid,
        booking_id: Uuid,
    ) -> Result<bool, Error> {
        async {
            let mut tx = db::user_tx(&self.pool, guest_id).await?;
            let recent: Option<bool> = sqlx::query_scalar(
                "SELECT coalesce(checked_at > clock_timestamp() - interval '3 seconds', false)
                 FROM app.guest_payments WHERE booking_id = $1 AND guest_id = $2",
            )
            .bind(booking_id)
            .bind(guest_id)
            .fetch_optional(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(recent.unwrap_or(true))
        }
        .await
        .map_err(failed("read when the payment was checked"))
    }

    pub async fn claim(&self, held: Held) -> Result<Claimed, Error> {
        async {
            let row = leased(
                "SELECT outcome, booking_status, payment_status, checkout_session_id,
                        payment_intent_id, out_of_time, guest_id, host_id
                 FROM app.claim_guest_payment($1, $2)",
                held,
            )
            .fetch_optional(&self.pool)
            .await?;
            let Some(row) = row else {
                return Ok(Claimed::NoPayment);
            };
            let outcome: String = row.try_get("outcome")?;
            match outcome.as_str() {
                "closed" => return Ok(Claimed::Closed),
                "busy" => return Ok(Claimed::Busy),
                _ => {}
            }
            let booking: String = row.try_get("booking_status")?;
            let payment: String = row.try_get("payment_status")?;
            Ok(Claimed::Yes(Claim {
                booking: Status::parse(&booking).ok_or_else(|| unknown(&booking))?,
                payment: PaymentStatus::parse(&payment).ok_or_else(|| unknown(&payment))?,
                session_id: row.try_get("checkout_session_id")?,
                intent_id: row.try_get("payment_intent_id")?,
                out_of_time: row.try_get("out_of_time")?,
                guest_id: row.try_get("guest_id")?,
                host_id: row.try_get("host_id")?,
            }))
        }
        .await
        .map_err(failed("claim guest payment"))
    }

    pub async fn free(&self, held: Held, problem: &str) -> Result<(), Error> {
        let query = leased("SELECT app.free_guest_payment($1, $2, $3)", held).bind(problem);
        self.change("free guest payment", query).await
    }

    pub async fn save_checkout(&self, held: Held, session_id: &str) -> Result<(), Error> {
        let query = leased("SELECT app.save_guest_checkout($1, $2, $3)", held).bind(session_id);
        self.change("save checkout", query).await
    }

    pub async fn record_hold(
        &self,
        held: Held,
        intent_id: &str,
        charge_id: &str,
    ) -> Result<Status, Error> {
        let status: String = leased("SELECT app.record_guest_hold($1, $2, $3, $4)", held)
            .bind(intent_id)
            .bind(charge_id)
            .fetch_one(&self.pool)
            .await
            .and_then(|row| row.try_get(0))
            .map_err(failed("record the hold"))?;
        Status::parse(&status)
            .ok_or_else(|| unknown(&status))
            .map_err(failed("record the hold"))
    }

    pub async fn begin_capture(&self, held: Held) -> Result<String, Error> {
        leased("SELECT app.begin_guest_capture($1, $2)", held)
            .fetch_one(&self.pool)
            .await
            .and_then(|row| row.try_get(0))
            .map_err(failed("begin the charge"))
    }

    pub async fn record_charge(
        &self,
        held: Held,
        charge_id: &str,
        transfer_id: &str,
        charged_at: Option<DateTime<Utc>>,
    ) -> Result<bool, Error> {
        leased("SELECT app.record_guest_charge($1, $2, $3, $4, $5)", held)
            .bind(charge_id)
            .bind(transfer_id)
            .bind(charged_at)
            .fetch_one(&self.pool)
            .await
            .and_then(|row| row.try_get(0))
            .map_err(failed("record the charge"))
    }

    pub async fn begin_release(&self, held: Held) -> Result<String, Error> {
        leased("SELECT app.begin_guest_release($1, $2)", held)
            .fetch_one(&self.pool)
            .await
            .and_then(|row| row.try_get(0))
            .map_err(failed("begin the release"))
    }

    pub async fn finish_release(&self, held: Held) -> Result<(), Error> {
        let query = leased("SELECT app.finish_guest_release($1, $2)", held);
        self.change("finish the release", query).await
    }

    pub async fn fail(&self, held: Held, hold_is_gone: bool) -> Result<(), Error> {
        let query = leased("SELECT app.fail_guest_payment($1, $2, $3)", held).bind(hold_is_gone);
        self.change("record the failed payment", query).await
    }

    pub async fn due(&self, batch_size: i32) -> Result<Vec<Uuid>, Error> {
        sqlx::query_scalar("SELECT due_booking FROM app.guest_payments_due($1)")
            .bind(batch_size)
            .fetch_all(&self.pool)
            .await
            .map_err(failed("list open guest payments"))
    }

    pub async fn booking_of(&self, stripe_object: &str) -> Result<Option<Uuid>, Error> {
        sqlx::query_scalar("SELECT app.guest_payment_booking($1)")
            .bind(stripe_object)
            .fetch_one(&self.pool)
            .await
            .map_err(failed("find the payment in an event"))
    }
}
