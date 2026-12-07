use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, PgPool, Row};
use uuid::Uuid;

use super::{
    AutoMessage, Candidate, Error, Input, MAX_PER_LISTING, Outbox, Outgoing, Overview, Posted,
    Sealed, Store, Trigger, Vault,
};
use crate::db;
use crate::stays::{ArrivalDetails, Schedule};

pub struct PostgresAutoMessageStore {
    pool: PgPool,
}

impl PostgresAutoMessageStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    async fn select_sealed(
        &self,
        viewer_id: Uuid,
        message_ids: &[Uuid],
    ) -> Result<Vec<Sealed>, sqlx::Error> {
        let mut tx = db::user_tx(&self.pool, viewer_id).await?;
        let rows = sqlx::query(
            "SELECT p.message_id, p.body, c.host_id = $1, b.status, b.starts_on, b.ends_on,
			        to_char(l.check_in_time, 'HH24:MI'), to_char(l.check_out_time, 'HH24:MI'), l.time_zone,
			        s.checked_out_at, b.decided_at, COALESCE(n.display_name, ''), l.title,
			        COALESCE(a.entry_instructions, ''), COALESCE(a.entry_code, ''), COALESCE(a.wifi_name, ''),
			        COALESCE(a.wifi_password, ''), COALESCE(a.checkout_instructions, '')
			 FROM app.message_private_bodies p
			 JOIN app.messages m ON m.id = p.message_id
			 JOIN app.conversations c ON c.id = m.conversation_id
			 JOIN app.bookings b ON b.id = p.booking_id AND b.guest_id = c.guest_id AND b.listing_id = c.listing_id
			 JOIN app.listings l ON l.id = b.listing_id
			 LEFT JOIN app.booking_stays s ON s.booking_id = b.id
			 LEFT JOIN app.account_names n ON n.account_id = b.guest_id
			 LEFT JOIN app.listing_arrival_guides a ON a.listing_id = l.id
			 WHERE p.message_id = ANY($2) AND (c.guest_id = $1 OR c.host_id = $1)",
        )
        .bind(viewer_id)
        .bind(message_ids.to_vec())
        .fetch_all(&mut *tx)
        .await?;
        let sealed = rows.iter().map(sealed_from).collect::<Result<_, _>>()?;
        tx.commit().await?;
        Ok(sealed)
    }
}

fn failed(context: &'static str) -> impl Fn(sqlx::Error) -> Error {
    move |error| Error::Database(context, error)
}

fn message_from(row: &PgRow) -> Result<AutoMessage, sqlx::Error> {
    Ok(AutoMessage {
        id: row.try_get(0)?,
        listing_id: row.try_get(1)?,
        input: Input {
            name: row.try_get(2)?,
            trigger: Trigger::from(row.try_get::<String, _>(3)?),
            body: row.try_get(4)?,
            private: row.try_get(5)?,
            enabled: row.try_get(6)?,
        },
        updated_at: row.try_get(7)?,
    })
}

fn candidate_from(row: &PgRow) -> Result<Candidate, sqlx::Error> {
    Ok(Candidate {
        booking_id: row.try_get(0)?,
        auto_message_id: row.try_get(1)?,
        trigger: Trigger::from(row.try_get::<String, _>(2)?),
        body: row.try_get(3)?,
        private: row.try_get(4)?,
        quotes_secret: row.try_get(5)?,
        has_arrival_guide: row.try_get(6)?,
        has_entry_code: row.try_get(7)?,
        active_since: row.try_get(8)?,
        updated_at: row.try_get(9)?,
        confirmed_at: row.try_get(10)?,
        starts_on: row.try_get(11)?,
        ends_on: row.try_get(12)?,
        schedule: Schedule {
            check_in_time: row.try_get(13)?,
            check_out_time: row.try_get(14)?,
            time_zone: row.try_get(15)?,
        },
        guest_name: row.try_get(16)?,
        listing_title: row.try_get(17)?,
    })
}

fn sealed_from(row: &PgRow) -> Result<Sealed, sqlx::Error> {
    Ok(Sealed {
        message_id: row.try_get(0)?,
        template: row.try_get(1)?,
        viewer_is_host: row.try_get(2)?,
        booking_status: row.try_get(3)?,
        starts_on: row.try_get(4)?,
        ends_on: row.try_get(5)?,
        schedule: Schedule {
            check_in_time: row.try_get(6)?,
            check_out_time: row.try_get(7)?,
            time_zone: row.try_get(8)?,
        },
        checked_out_at: row.try_get(9)?,
        approved_at: row.try_get(10)?,
        guest_name: row.try_get(11)?,
        listing_title: row.try_get(12)?,
        arrival: ArrivalDetails {
            entry_instructions: row.try_get(13)?,
            entry_code: row.try_get(14)?,
            wifi_name: row.try_get(15)?,
            wifi_password: row.try_get(16)?,
            checkout_instructions: row.try_get(17)?,
        },
    })
}

async fn lock_scope(
    connection: &mut PgConnection,
    host_id: Uuid,
    listing_id: Option<Uuid>,
) -> Result<(), Error> {
    let Some(listing_id) = listing_id else {
        sqlx::query("SELECT id FROM app.accounts WHERE id = $1 FOR NO KEY UPDATE")
            .bind(host_id)
            .fetch_one(connection)
            .await
            .map_err(failed("lock host"))?;
        return Ok(());
    };
    sqlx::query("SELECT id FROM app.listings WHERE id = $1 AND host_id = $2 FOR UPDATE")
        .bind(listing_id)
        .bind(host_id)
        .fetch_optional(connection)
        .await
        .map_err(failed("lock listing"))?
        .ok_or(Error::ListingNotFound)?;
    Ok(())
}

#[async_trait]
impl Store for PostgresAutoMessageStore {
    async fn overview(&self, host_id: Uuid, listing_id: Option<Uuid>) -> Result<Overview, Error> {
        let mut tx = db::user_tx(&self.pool, host_id).await?;
        let mut overview = Overview::default();
        if let Some(listing_id) = listing_id {
            overview.listing_title =
                sqlx::query_scalar("SELECT title FROM app.listings WHERE id = $1 AND host_id = $2")
                    .bind(listing_id)
                    .bind(host_id)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(failed("select listing"))?
                    .ok_or(Error::ListingNotFound)?;
        }
        let rows = sqlx::query(
            "SELECT id, listing_id, name, trigger, body, private, enabled, updated_at
			 FROM app.listing_auto_messages
			 WHERE listing_id IS NOT DISTINCT FROM $1::uuid AND host_id = $2
			 ORDER BY array_position(
			     ARRAY['booking_confirmed', 'before_check_in', 'check_in_day', 'check_out_eve', 'check_out_day'], trigger),
			     created_at, id",
        )
        .bind(listing_id)
        .bind(host_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(failed("list automatic messages"))?;
        overview.messages = rows
            .iter()
            .map(message_from)
            .collect::<Result<_, _>>()
            .map_err(failed("list automatic messages"))?;
        tx.commit().await?;
        Ok(overview)
    }

    async fn create(
        &self,
        host_id: Uuid,
        message: &AutoMessage,
        at: DateTime<Utc>,
    ) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, host_id).await?;
        lock_scope(&mut tx, host_id, message.listing_id).await?;
        let existing: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.listing_auto_messages
			 WHERE listing_id IS NOT DISTINCT FROM $1::uuid AND host_id = $2",
        )
        .bind(message.listing_id)
        .bind(host_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(failed("count automatic messages"))?;
        if existing >= MAX_PER_LISTING {
            return Err(Error::TooMany);
        }
        sqlx::query(
            "INSERT INTO app.listing_auto_messages
			     (id, listing_id, host_id, name, trigger, body, private, enabled, active_since, created_at, updated_at)
			 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $9, $9)",
        )
        .bind(message.id)
        .bind(message.listing_id)
        .bind(host_id)
        .bind(&message.input.name)
        .bind(message.input.trigger.as_str())
        .bind(&message.input.body)
        .bind(message.input.private)
        .bind(message.input.enabled)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(failed("insert automatic message"))?;
        tx.commit().await?;
        Ok(())
    }

    async fn update(
        &self,
        host_id: Uuid,
        message: &AutoMessage,
        at: DateTime<Utc>,
    ) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, host_id).await?;
        let updated = sqlx::query(
            "UPDATE app.listing_auto_messages
			 SET active_since = CASE WHEN trigger <> $5 OR ($8 AND NOT enabled) THEN $9 ELSE active_since END,
			     name = $4, trigger = $5, body = $6, private = $7, enabled = $8, updated_at = $9
			 WHERE id = $1 AND listing_id IS NOT DISTINCT FROM $2::uuid AND host_id = $3",
        )
        .bind(message.id)
        .bind(message.listing_id)
        .bind(host_id)
        .bind(&message.input.name)
        .bind(message.input.trigger.as_str())
        .bind(&message.input.body)
        .bind(message.input.private)
        .bind(message.input.enabled)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(failed("update automatic message"))?;
        if updated.rows_affected() == 0 {
            return Err(Error::MessageNotFound);
        }
        tx.commit().await?;
        Ok(())
    }

    async fn delete(
        &self,
        host_id: Uuid,
        listing_id: Option<Uuid>,
        message_id: Uuid,
    ) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, host_id).await?;
        let deleted = sqlx::query(
            "DELETE FROM app.listing_auto_messages
			 WHERE id = $1 AND listing_id IS NOT DISTINCT FROM $2::uuid AND host_id = $3",
        )
        .bind(message_id)
        .bind(listing_id)
        .bind(host_id)
        .execute(&mut *tx)
        .await
        .map_err(failed("delete automatic message"))?;
        if deleted.rows_affected() == 0 {
            return Err(Error::MessageNotFound);
        }
        tx.commit().await?;
        Ok(())
    }
}

#[async_trait]
impl Outbox for PostgresAutoMessageStore {
    async fn candidates(
        &self,
        after_booking: Uuid,
        after_message: Uuid,
        limit: i32,
    ) -> Result<Vec<Candidate>, Error> {
        let rows = sqlx::query(
            "SELECT booking_id, auto_message_id, trigger, body, private, quotes_secret, has_arrival_guide, has_entry_code,
		        active_since, updated_at, confirmed_at, starts_on, ends_on,
		        check_in_time, check_out_time, time_zone, guest_name, listing_title
		 FROM app.auto_message_candidates($1, $2, $3)",
        )
        .bind(after_booking)
        .bind(after_message)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(failed("query candidates"))?;
        rows.iter()
            .map(candidate_from)
            .collect::<Result<_, _>>()
            .map_err(failed("read candidates"))
    }

    async fn post(
        &self,
        candidate: &Candidate,
        outgoing: &Outgoing,
    ) -> Result<Option<Posted>, Error> {
        let rows = sqlx::query(
            "SELECT conversation_id, guest_id, host_id, created_at
		 FROM app.post_auto_message($1, $2, $3, $4, $5, $6, NULLIF($7, ''))",
        )
        .bind(candidate.booking_id)
        .bind(candidate.auto_message_id)
        .bind(candidate.updated_at)
        .bind(outgoing.message_id)
        .bind(outgoing.conversation_id)
        .bind(&outgoing.body)
        .bind(&outgoing.private_body)
        .fetch_all(&self.pool)
        .await
        .map_err(failed("post automatic message"))?;
        rows.first()
            .map(|row| {
                Ok(Posted {
                    conversation_id: row.try_get(0)?,
                    guest_id: row.try_get(1)?,
                    host_id: row.try_get(2)?,
                    created_at: row.try_get(3)?,
                })
            })
            .transpose()
            .map_err(failed("post automatic message"))
    }
}

#[async_trait]
impl Vault for PostgresAutoMessageStore {
    async fn sealed(&self, viewer_id: Uuid, message_ids: &[Uuid]) -> Result<Vec<Sealed>, Error> {
        self.select_sealed(viewer_id, message_ids)
            .await
            .map_err(failed("select private details"))
    }
}
