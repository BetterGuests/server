use std::collections::HashMap;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgPool, Row};
use uuid::Uuid;

use super::{Ban, Booking, Error, PAUSE_REASON, Request, Store};
use crate::auth::{BanChecker, BoxError};
use crate::db;

const FOREIGN_KEY_VIOLATION: &str = "23503";
const UNIQUE_VIOLATION: &str = "23505";
const INSUFFICIENT_PRIVILEGE: &str = "42501";

#[derive(Clone)]
pub struct PostgresBanStore {
    pool: PgPool,
}

impl PostgresBanStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    async fn select_banned(&self, account_id: Uuid) -> Result<bool, sqlx::Error> {
        let mut tx = db::user_tx(&self.pool, account_id).await?;
        let banned = sqlx::query_scalar("SELECT app.is_banned($1)")
            .bind(account_id)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(banned)
    }
}

#[async_trait]
impl BanChecker for PostgresBanStore {
    async fn is_banned(&self, account_id: Uuid) -> Result<bool, BoxError> {
        self.select_banned(account_id)
            .await
            .map_err(|error| Box::new(Error::Database("select ban", error)) as BoxError)
    }
}

fn failed(context: &'static str) -> impl FnOnce(sqlx::Error) -> Error {
    move |error| Error::Database(context, error)
}

fn refused_insert(error: sqlx::Error) -> Error {
    match db::error_code(&error).as_deref() {
        Some(FOREIGN_KEY_VIOLATION) => Error::AccountNotFound,
        Some(UNIQUE_VIOLATION) => Error::AlreadyBanned,
        Some(INSUFFICIENT_PRIVILEGE) => Error::CannotBanAdmin,
        _ => Error::Database("insert ban", error),
    }
}

async fn ensure_account(connection: &mut PgConnection, account_id: Uuid) -> Result<(), Error> {
    sqlx::query("INSERT INTO app.accounts (id) VALUES ($1) ON CONFLICT (id) DO NOTHING")
        .bind(account_id)
        .execute(connection)
        .await
        .map_err(failed("ensure account"))?;
    Ok(())
}

#[async_trait]
impl Store for PostgresBanStore {
    async fn ban(
        &self,
        admin_id: Uuid,
        ban_id: Uuid,
        request: &Request,
        at: DateTime<Utc>,
    ) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, admin_id)
            .await
            .map_err(failed("begin"))?;
        ensure_account(&mut tx, admin_id).await?;
        sqlx::query(
            "INSERT INTO app.account_bans (id, account_id, account_name, reason, banned_by, banned_at)
             VALUES ($1, $2, left(COALESCE(
                 (SELECT NULLIF(n.display_name, '') FROM app.account_names n WHERE n.account_id = $2),
                 (SELECT l.host_name FROM app.listings l WHERE l.host_id = $2 AND l.host_name <> '' ORDER BY l.id LIMIT 1),
                 (SELECT r.subject_name FROM app.user_reports r WHERE r.subject_id = $2 ORDER BY r.created_at DESC LIMIT 1),
                 'Member'), 200), $3, $4, $5)",
        )
        .bind(ban_id)
        .bind(request.account_id)
        .bind(&request.reason)
        .bind(admin_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(refused_insert)?;
        sqlx::query(
            "INSERT INTO app.listing_suspensions (listing_id, host_id, reason, paused_by)
             SELECT l.id, l.host_id, $2, 'ban' FROM app.listings l
             WHERE l.host_id = $1 AND l.status = 'published'
             ON CONFLICT (listing_id) DO UPDATE
             SET reason = EXCLUDED.reason, paused_by = 'ban', created_at = now(), lifted_at = NULL, lifted_by = NULL
             WHERE app.listing_suspensions.lifted_at IS NOT NULL OR app.listing_suspensions.paused_by = 'verification'",
        )
        .bind(request.account_id)
        .bind(PAUSE_REASON)
        .execute(&mut *tx)
        .await
        .map_err(failed("pause listings"))?;
        tx.commit().await.map_err(failed("commit"))
    }

    async fn lift(&self, admin_id: Uuid, ban_id: Uuid, at: DateTime<Utc>) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, admin_id)
            .await
            .map_err(failed("begin"))?;
        ensure_account(&mut tx, admin_id).await?;
        let account_id: Uuid = sqlx::query_scalar(
            "UPDATE app.account_bans SET lifted_at = $2, lifted_by = $3
             WHERE id = $1 AND lifted_at IS NULL
             RETURNING account_id",
        )
        .bind(ban_id)
        .bind(at)
        .bind(admin_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(failed("lift ban"))?
        .ok_or(Error::BanNotFound)?;
        sqlx::query(
            "UPDATE app.listing_suspensions SET lifted_at = $2, lifted_by = $3
             WHERE host_id = $1 AND paused_by = 'ban' AND lifted_at IS NULL",
        )
        .bind(account_id)
        .bind(at)
        .bind(admin_id)
        .execute(&mut *tx)
        .await
        .map_err(failed("reopen listings"))?;
        tx.commit().await.map_err(failed("commit"))
    }

    async fn list(&self, admin_id: Uuid, limit: i64) -> Result<Vec<Ban>, Error> {
        let mut tx = db::user_tx(&self.pool, admin_id)
            .await
            .map_err(failed("select bans"))?;
        let rows = sqlx::query(
            "SELECT id, account_id, account_name, reason, banned_at, lifted_at
             FROM app.account_bans WHERE lifted_at IS NULL
             ORDER BY banned_at DESC, id LIMIT $1",
        )
        .bind(limit)
        .fetch_all(&mut *tx)
        .await
        .map_err(failed("select bans"))?;
        let mut found = rows
            .iter()
            .map(|row| {
                Ok(Ban {
                    id: row.try_get(0)?,
                    account_id: row.try_get(1)?,
                    name: row.try_get(2)?,
                    reason: row.try_get(3)?,
                    banned_at: row.try_get(4)?,
                    lifted_at: row.try_get(5)?,
                    bookings: Vec::new(),
                })
            })
            .collect::<Result<Vec<Ban>, sqlx::Error>>()
            .map_err(failed("select bans"))?;
        attach_upcoming_bookings(&mut tx, &mut found).await?;
        tx.commit().await.map_err(failed("select bans"))?;
        Ok(found)
    }
}

async fn attach_upcoming_bookings(
    connection: &mut PgConnection,
    found: &mut [Ban],
) -> Result<(), Error> {
    let positions: HashMap<Uuid, usize> = found
        .iter()
        .enumerate()
        .map(|(index, ban)| (ban.account_id, index))
        .collect();
    let banned: Vec<Uuid> = found.iter().map(|ban| ban.account_id).collect();
    let rows = sqlx::query(
        "SELECT b.id, l.title, b.guest_id, l.host_id, to_char(b.starts_on, 'YYYY-MM-DD'), to_char(b.ends_on, 'YYYY-MM-DD'),
                b.status
         FROM app.bookings b
         JOIN app.listings l ON l.id = b.listing_id
         WHERE (b.guest_id = ANY($1) OR l.host_id = ANY($1))
           AND b.status IN ('awaiting_payment', 'requested', 'confirmed')
           AND b.ends_on >= current_date
         ORDER BY b.starts_on, b.id",
    )
    .bind(banned)
    .fetch_all(connection)
    .await
    .map_err(failed("select upcoming bookings"))?;
    for row in rows {
        let scan = || -> Result<(Booking, Uuid, Uuid), sqlx::Error> {
            let booking = Booking {
                id: row.try_get(0)?,
                listing_title: row.try_get(1)?,
                banned_is_host: false,
                starts_on: row.try_get(4)?,
                ends_on: row.try_get(5)?,
                status: row.try_get(6)?,
            };
            Ok((booking, row.try_get(2)?, row.try_get(3)?))
        };
        let (mut booking, guest_id, host_id) = scan().map_err(failed("scan upcoming booking"))?;
        if let Some(&index) = positions.get(&guest_id) {
            found[index].bookings.push(booking.clone());
        }
        if let Some(&index) = positions.get(&host_id) {
            booking.banned_is_host = true;
            found[index].bookings.push(booking);
        }
    }
    Ok(())
}
