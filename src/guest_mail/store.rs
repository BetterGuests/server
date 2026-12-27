use chrono::{DateTime, NaiveDate, Utc};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::Error;
use crate::db;
use crate::site_bookings::PostedMessage;

pub struct PostgresStore {
    pool: PgPool,
}

pub struct Incoming {
    pub email_id: String,
    pub address: String,
    pub guest_id: Uuid,
    pub tried: i32,
}

pub struct Outgoing {
    pub id: Uuid,
    pub message_id: Uuid,
    pub body: String,
    pub address: String,
    pub reply_to: Option<String>,
    pub subject: Option<String>,
    pub reply_message_id: Option<String>,
    pub guest_id: Uuid,
    pub host_id: Uuid,
    pub reservation_id: Option<String>,
}

pub struct Said<'a> {
    pub address: &'a str,
    pub email_id: &'a str,
    pub by_host: bool,
    pub key: &'a [u8],
    pub body: &'a str,
    pub message_id: Uuid,
}

fn failed(action: &'static str) -> impl FnOnce(sqlx::Error) -> Error {
    move |source| Error::Database { action, source }
}

impl PostgresStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub async fn open_address(
        &self,
        guest_id: Uuid,
        listing_id: Uuid,
        starts_on: NaiveDate,
        ends_on: NaiveDate,
        new_address: &str,
    ) -> Result<Option<String>, Error> {
        async {
            let mut tx = db::user_tx(&self.pool, guest_id).await?;
            let address: Option<String> =
                sqlx::query_scalar("SELECT app.open_relay_address($1, $2, $3, $4)")
                    .bind(listing_id)
                    .bind(starts_on)
                    .bind(ends_on)
                    .bind(new_address)
                    .fetch_one(&mut *tx)
                    .await?;
            tx.commit().await?;
            Ok(address)
        }
        .await
        .map_err(failed("open a booking email address"))
    }

    pub async fn receive(&self, email_id: &str, recipients: &[String]) -> Result<i64, Error> {
        sqlx::query_scalar("SELECT app.receive_relay_email($1, $2)")
            .bind(email_id)
            .bind(recipients)
            .fetch_one(&self.pool)
            .await
            .map_err(failed("save a received email"))
    }

    pub async fn claim_incoming(&self) -> Result<Option<Incoming>, Error> {
        async {
            sqlx::query("SELECT * FROM app.claim_relay_incoming()")
                .fetch_optional(&self.pool)
                .await?
                .map(|row| {
                    Ok(Incoming {
                        email_id: row.try_get("claimed_email")?,
                        address: row.try_get("claimed_address")?,
                        guest_id: row.try_get("claimed_guest")?,
                        tried: row.try_get("tried")?,
                    })
                })
                .transpose()
        }
        .await
        .map_err(failed("claim a received email"))
    }

    pub async fn finish_incoming(&self, incoming: &Incoming) -> Result<(), Error> {
        sqlx::query("SELECT app.finish_relay_incoming($1, $2)")
            .bind(&incoming.email_id)
            .bind(&incoming.address)
            .execute(&self.pool)
            .await
            .map_err(failed("finish a received email"))?;
        Ok(())
    }

    pub async fn hear_from_hospitable(
        &self,
        address: &str,
        reply_to: Option<&str>,
        subject: &str,
        message_id: &str,
    ) -> Result<(), Error> {
        sqlx::query("SELECT app.hear_from_hospitable($1, $2, $3, $4)")
            .bind(address)
            .bind(reply_to)
            .bind(subject)
            .bind(message_id)
            .execute(&self.pool)
            .await
            .map_err(failed("save where to answer Hospitable"))?;
        Ok(())
    }

    pub async fn post(&self, said: Said<'_>) -> Result<Option<PostedMessage>, Error> {
        let row: Option<(Uuid, Uuid, Uuid, DateTime<Utc>)> = sqlx::query_as(
            "SELECT thread, guest, host, posted_at
             FROM app.post_relay_message($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(said.address)
        .bind(said.email_id)
        .bind(said.by_host)
        .bind(said.key)
        .bind(said.body)
        .bind(said.message_id)
        .bind(Uuid::new_v4())
        .fetch_optional(&self.pool)
        .await
        .map_err(failed("post an emailed message"))?;
        Ok(row.map(
            |(conversation_id, guest_id, host_id, created_at)| PostedMessage {
                conversation_id,
                guest_id,
                host_id,
                created_at,
            },
        ))
    }

    pub async fn claim_outgoing(&self) -> Result<Option<Outgoing>, Error> {
        async {
            sqlx::query("SELECT * FROM app.claim_relay_outgoing()")
                .fetch_optional(&self.pool)
                .await?
                .map(|row| {
                    Ok(Outgoing {
                        id: row.try_get("claimed_id")?,
                        message_id: row.try_get("claimed_message")?,
                        body: row.try_get("message_body")?,
                        address: row.try_get("claimed_address")?,
                        reply_to: row.try_get("claimed_reply_to")?,
                        subject: row.try_get("claimed_subject")?,
                        reply_message_id: row.try_get("claimed_reply_message_id")?,
                        guest_id: row.try_get("claimed_guest")?,
                        host_id: row.try_get("claimed_host")?,
                        reservation_id: row.try_get("claimed_reservation")?,
                    })
                })
                .transpose()
        }
        .await
        .map_err(failed("claim a message for Hospitable"))
    }

    pub async fn mark_sent(&self, id: Uuid) -> Result<(), Error> {
        sqlx::query("SELECT app.mark_relay_sent($1)")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(failed("mark a message sent to Hospitable"))?;
        Ok(())
    }

    pub async fn mark_missed(&self, id: Uuid) -> Result<(), Error> {
        sqlx::query("SELECT app.mark_relay_missed($1)")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(failed("mark a message missed by Hospitable"))?;
        Ok(())
    }

    pub async fn note_email(&self, address: &str, used_email: &str) -> Result<(), Error> {
        sqlx::query("SELECT app.note_relay_email($1, $2)")
            .bind(address)
            .bind(used_email)
            .execute(&self.pool)
            .await
            .map_err(failed("note the email of a booking"))?;
        Ok(())
    }

    pub async fn give_up_on_old_messages(&self) -> Result<i64, Error> {
        sqlx::query_scalar("SELECT app.give_up_on_relay_messages()")
            .fetch_one(&self.pool)
            .await
            .map_err(failed("give up on messages for Hospitable"))
    }

    pub async fn forget_old(&self) -> Result<(), Error> {
        sqlx::query("SELECT app.forget_old_relay_mail()")
            .execute(&self.pool)
            .await
            .map_err(failed("forget old booking emails"))?;
        Ok(())
    }
}
