use chrono::{DateTime, Utc};
use sqlx::postgres::{PgArguments, PgRow};
use sqlx::query::QueryScalar;
use sqlx::{PgPool, Postgres, Row};
use uuid::Uuid;

use super::{
    Claimed, Dispute, Error, Kept, KnownEmails, Match, Overview, PostedMessage, SentBooking,
    SiteBooking, State, TeamView, UnclearBooking,
};
use crate::third_party_integrations::pms::{SiteMessage, SiteReservation};
use crate::{db, fees};

const MOST_LISTED: i32 = 200;
const CODE_LENGTH: usize = 8;

pub struct PostgresStore {
    pool: PgPool,
}

fn failed(action: &'static str) -> impl FnOnce(sqlx::Error) -> Error {
    move |source| Error::Database { action, source }
}

fn our_code(booking_id: Uuid) -> String {
    let id = booking_id.simple().to_string().to_uppercase();
    format!("BG-{}", &id[..CODE_LENGTH])
}

fn expected_fee(total_cents: Option<i64>, cleaning_cents: Option<i64>) -> Option<i64> {
    Some(fees::host_booking_fee(total_cents? - cleaning_cents?))
}

fn unclear(row: &PgRow) -> Result<UnclearBooking, sqlx::Error> {
    Ok(UnclearBooking {
        id: row.try_get("unclear_id")?,
        listing_id: row.try_get("unclear_listing")?,
        listing_title: row.try_get("listing_title")?,
        starts_on: row.try_get("stay_from")?,
        ends_on: row.try_get("stay_to")?,
        confirmation_code: row.try_get("code")?,
        pms_reservation_id: row.try_get("pms_number")?,
        total_cents: row.try_get("stay_total")?,
        own: row.try_get("own")?,
    })
}

fn site_booking(row: &PgRow) -> Result<SiteBooking, sqlx::Error> {
    let status: String = row.try_get(5)?;
    let total_cents: Option<i64> = row.try_get(6)?;
    let charged: Option<i64> = row.try_get(7)?;
    let cleaning_cents: Option<i64> = row.try_get(18)?;
    let expected = expected_fee(total_cents, cleaning_cents)
        .filter(|_| ["asked", "booked"].contains(&status.as_str()));
    let (disputed, settled): (bool, bool) = (row.try_get(16)?, row.try_get(17)?);
    let dispute = match (disputed, settled, status.as_str()) {
        (false, ..) => None,
        (true, true, "denied") => Some("refunded"),
        (true, true, _) => Some("kept"),
        (true, false, _) => Some("open"),
    };
    Ok(SiteBooking {
        id: row.try_get(0)?,
        listing_id: row.try_get(1)?,
        listing_title: row.try_get(2)?,
        starts_on: row.try_get(3)?,
        ends_on: row.try_get(4)?,
        status,
        total_cents,
        cleaning_cents,
        fee_cents: charged.or(expected),
        fee_status: row.try_get(8)?,
        booked_at: row.try_get(9)?,
        sent_at: row.try_get(10)?,
        reserved_at: row.try_get(11)?,
        matched_by: row.try_get(12)?,
        host_agreed: row.try_get(13)?,
        confirmation_code: row.try_get(14)?,
        pms_reservation_id: row.try_get(15)?,
        dispute,
    })
}

fn sent_booking(row: &PgRow) -> Result<SentBooking, sqlx::Error> {
    let id = row.try_get("sent_booking")?;
    Ok(SentBooking {
        id,
        code: our_code(id),
        listing_id: row.try_get("sent_listing")?,
        listing_title: row.try_get("listing_title")?,
        starts_on: row.try_get("stay_from")?,
        ends_on: row.try_get("stay_to")?,
        status: row.try_get("booking_status")?,
        confirmation_code: row.try_get("code")?,
        pms_reservation_id: row.try_get("pms_number")?,
        sent_at: row.try_get("sent_on")?,
        fee_cents: row.try_get("fee")?,
        fee_status: row.try_get("fee_state")?,
    })
}

fn dispute(row: &PgRow) -> Result<Dispute, sqlx::Error> {
    Ok(Dispute {
        id: row.try_get("dispute_id")?,
        listing_id: row.try_get("dispute_listing")?,
        listing_title: row.try_get("listing_title")?,
        starts_on: row.try_get("stay_from")?,
        ends_on: row.try_get("stay_to")?,
        sent_at: row.try_get("sent_at")?,
        reserved_at: row.try_get("made_at")?,
        matched_by: row.try_get("how")?,
        host_agreed: row.try_get("host_agreed")?,
        confirmation_code: row.try_get("code")?,
        pms_reservation_id: row.try_get("pms_number")?,
        total_cents: row.try_get("stay_total")?,
        cleaning_cents: row.try_get("stay_cleaning")?,
        fee_cents: row.try_get("fee")?,
        disputed_at: row.try_get("asked_at")?,
        reason: row.try_get("reason")?,
        own: row.try_get("own")?,
    })
}

impl PostgresStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub async fn claim(&self) -> Result<Option<Claimed>, Error> {
        async {
            sqlx::query("SELECT * FROM app.claim_site_booking()")
                .fetch_optional(&self.pool)
                .await?
                .map(|row| {
                    Ok(Claimed {
                        id: row.try_get("claimed_id")?,
                        listing_id: row.try_get("claimed_listing")?,
                        host_id: row.try_get("claimed_host")?,
                        guest_id: row.try_get("claimed_guest")?,
                        state: State::from_status(row.try_get("claimed_status")?),
                        starts_on: row.try_get("claimed_starts")?,
                        ends_on: row.try_get("claimed_ends")?,
                        reservation_id: row.try_get("claimed_reservation")?,
                        sent_at: row.try_get("sent_at")?,
                        held_until: row.try_get("held_until")?,
                        last_look: row.try_get("last_look")?,
                        before_stay: row.try_get("before_stay")?,
                    })
                })
                .transpose()
        }
        .await
        .map_err(failed("claim site booking"))
    }

    pub async fn finish_look(&self, claimed: &Claimed) -> Result<(), Error> {
        sqlx::query("SELECT app.finish_site_look($1, $2)")
            .bind(claimed.id)
            .bind(claimed.held_until)
            .execute(&self.pool)
            .await
            .map_err(failed("finish looking for a site booking"))?;
        Ok(())
    }

    pub async fn claim_messages(&self) -> Result<Option<(Uuid, Uuid, String)>, Error> {
        sqlx::query_as(
            "SELECT claimed_id, claimed_host, claimed_reservation FROM app.claim_site_booking_messages()",
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(failed("claim messages of a site booking"))
    }

    pub async fn pause_messages(&self, id: Uuid) -> Result<(), Error> {
        sqlx::query("SELECT app.pause_site_booking_messages($1)")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(failed("pause messages of a site booking"))?;
        Ok(())
    }

    pub async fn post_message(
        &self,
        id: Uuid,
        fingerprint: &[u8],
        text_key: &[u8],
        there: &SiteMessage,
        body: &str,
        message_id: Uuid,
    ) -> Result<Option<PostedMessage>, Error> {
        let row: Option<(Uuid, Uuid, Uuid, DateTime<Utc>)> = sqlx::query_as(
            "SELECT thread, guest, host, posted_at
             FROM app.post_site_booking_message($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(id)
        .bind(fingerprint)
        .bind(there.from_host)
        .bind(there.automatic)
        .bind(body)
        .bind(message_id)
        .bind(Uuid::new_v4())
        .bind(text_key)
        .fetch_optional(&self.pool)
        .await
        .map_err(failed("post a message of a site booking"))?;
        Ok(row.map(
            |(conversation_id, guest_id, host_id, created_at)| PostedMessage {
                conversation_id,
                guest_id,
                host_id,
                created_at,
            },
        ))
    }

    pub async fn record_match(&self, id: Uuid, found: &Match) -> Result<Option<Kept>, Error> {
        let there = &found.reservation;
        let row: Option<(String, Option<i64>, Option<i64>)> = sqlx::query_as(
            "SELECT new_status, kept_total, kept_cleaning
             FROM app.match_site_booking($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
        )
        .bind(id)
        .bind(&there.id)
        .bind(there.total_cents.filter(|cents| *cents > 0))
        .bind(there.cleaning_cents.filter(|cents| *cents >= 0))
        .bind(there.fees_listed)
        .bind(found.by.as_str())
        .bind(found.sure)
        .bind(there.confirmation_code.as_deref())
        .bind(there.booked_at)
        .bind(there.check_in)
        .bind(there.check_out)
        .fetch_optional(&self.pool)
        .await
        .map_err(failed("record site booking"))?;
        Ok(row.map(|(status, total_cents, cleaning_cents)| Kept {
            state: State::from_status(&status),
            total_cents,
            cleaning_cents,
        }))
    }

    pub async fn unused_on_hospitable(
        &self,
        listing_id: Uuid,
        found: &[SiteReservation],
    ) -> Result<Vec<String>, Error> {
        let (ids, codes): (Vec<String>, Vec<Option<&str>>) = found
            .iter()
            .map(|there| (there.id.clone(), there.confirmation_code.as_deref()))
            .unzip();
        sqlx::query_scalar("SELECT unused FROM app.unused_hospitable_reservations($1, $2, $3)")
            .bind(listing_id)
            .bind(ids)
            .bind(codes)
            .fetch_all(&self.pool)
            .await
            .map_err(failed("look for unused Hospitable bookings"))
    }

    pub async fn known_emails(&self, id: Uuid) -> Result<KnownEmails, Error> {
        let found: Vec<(String, bool)> =
            sqlx::query_as("SELECT known_email, from_before FROM app.emails_for_site_booking($1)")
                .bind(id)
                .fetch_all(&self.pool)
                .await
                .map_err(failed("read the emails of a site booking"))?;
        let mut known = KnownEmails::default();
        for (email, from_before) in found {
            if from_before {
                known.from_before.push(email);
            } else {
                known.sent.push(email);
            }
        }
        Ok(known)
    }

    pub async fn remember_email(&self, id: Uuid, email: &str) -> Result<(), Error> {
        sqlx::query("SELECT app.remember_guest_booking_email($1, $2)")
            .bind(id)
            .bind(email)
            .execute(&self.pool)
            .await
            .map_err(failed("remember the email a guest booked with"))?;
        Ok(())
    }

    pub async fn note_booking_email(&self, id: Uuid, email: &str) -> Result<(), Error> {
        sqlx::query("SELECT app.note_booking_email($1, $2)")
            .bind(id)
            .bind(email)
            .execute(&self.pool)
            .await
            .map_err(failed("note the email of a site booking"))?;
        Ok(())
    }

    pub async fn forget_sent_emails(&self) -> Result<(), Error> {
        sqlx::query("SELECT app.forget_sent_booking_emails()")
            .execute(&self.pool)
            .await
            .map_err(failed("forget old emails of site bookings"))?;
        Ok(())
    }

    pub async fn end(&self, id: Uuid) -> Result<(), Error> {
        sqlx::query("SELECT app.end_site_booking($1)")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(failed("end site booking"))?;
        Ok(())
    }

    pub async fn overview(&self, host_id: Uuid) -> Result<Overview, Error> {
        async {
            let mut tx = db::user_tx(&self.pool, host_id).await?;
            let guests_sent = sqlx::query_scalar(
                "SELECT count(DISTINCT guest_id) FROM app.site_bookings WHERE host_id = $1",
            )
            .bind(host_id)
            .fetch_one(&mut *tx)
            .await?;
            let bookings = sqlx::query(
                "SELECT s.id, s.listing_id, l.title, coalesce(s.stay_starts, s.starts_on),
                        coalesce(s.stay_ends, s.ends_on), s.status, s.total_cents,
                        c.amount_cents::bigint, c.status, s.booked_at, s.first_opened_at, s.reserved_at,
                        s.matched_by, s.answered_at IS NOT NULL AND s.booked_at IS NOT NULL, s.confirmation_code,
                        s.pms_reservation_id, s.disputed_at IS NOT NULL, s.dispute_settled_at IS NOT NULL,
                        s.cleaning_cents
                 FROM app.site_bookings s
                 JOIN app.listings l ON l.id = s.listing_id
                 LEFT JOIN app.host_fee_charges c ON c.booking_id = s.id
                 WHERE s.host_id = $1 AND s.status IN ('asked', 'booked', 'cancelled', 'denied')
                 ORDER BY s.status = 'asked' DESC, coalesce(s.booked_at, s.answered_at, s.opened_at) DESC
                 LIMIT $2",
            )
            .bind(host_id)
            .bind(MOST_LISTED)
            .fetch_all(&mut *tx)
            .await?
            .iter()
            .map(site_booking)
            .collect::<Result<Vec<_>, sqlx::Error>>()?;
            let sent = sqlx::query("SELECT * FROM app.sent_bookings_of_host($1)")
                .bind(MOST_LISTED)
                .fetch_all(&mut *tx)
                .await?
                .iter()
                .map(sent_booking)
                .collect::<Result<Vec<_>, sqlx::Error>>()?;
            tx.commit().await?;
            Ok(Overview {
                guests_sent,
                bookings,
                sent,
            })
        }
        .await
        .map_err(failed("list site bookings"))
    }

    pub async fn answer(&self, host_id: Uuid, id: Uuid, ours: bool) -> Result<(), Error> {
        let query = sqlx::query_scalar("SELECT app.answer_site_booking($1, $2)")
            .bind(id)
            .bind(ours);
        self.change(host_id, "answer about a site booking", query)
            .await
    }

    pub async fn dispute(&self, host_id: Uuid, id: Uuid, reason: &str) -> Result<(), Error> {
        let query = sqlx::query_scalar("SELECT app.dispute_site_booking($1, $2)")
            .bind(id)
            .bind(reason);
        self.change(host_id, "dispute a site booking", query).await
    }

    pub async fn settle_dispute(
        &self,
        admin_id: Uuid,
        id: Uuid,
        refund: bool,
    ) -> Result<(), Error> {
        let query = sqlx::query_scalar("SELECT app.settle_site_booking_dispute($1, $2)")
            .bind(id)
            .bind(refund);
        self.change(admin_id, "settle a site booking dispute", query)
            .await
    }

    pub async fn set_cleaning(
        &self,
        admin_id: Uuid,
        id: Uuid,
        cleaning_cents: i64,
    ) -> Result<(), Error> {
        let query = sqlx::query_scalar("SELECT app.set_site_booking_cleaning($1, $2)")
            .bind(id)
            .bind(cleaning_cents);
        self.change(admin_id, "add the cleaning fee of a site booking", query)
            .await
    }

    async fn change(
        &self,
        account_id: Uuid,
        action: &'static str,
        query: QueryScalar<'_, Postgres, bool, PgArguments>,
    ) -> Result<(), Error> {
        let changed = async {
            let mut tx = db::user_tx(&self.pool, account_id).await?;
            let changed = query.fetch_one(&mut *tx).await?;
            tx.commit().await?;
            Ok(changed)
        }
        .await
        .map_err(failed(action))?;
        if changed {
            Ok(())
        } else {
            Err(Error::NotFound)
        }
    }

    pub async fn for_the_team(&self, admin_id: Uuid) -> Result<TeamView, Error> {
        async {
            let mut tx = db::user_tx(&self.pool, admin_id).await?;
            let admin: bool = sqlx::query_scalar("SELECT app.is_admin()")
                .fetch_one(&mut *tx)
                .await?;
            if !admin {
                return Ok(None);
            }
            let disputes = sqlx::query("SELECT * FROM app.site_booking_disputes($1)")
                .bind(MOST_LISTED)
                .fetch_all(&mut *tx)
                .await?
                .iter()
                .map(dispute)
                .collect::<Result<Vec<_>, sqlx::Error>>()?;
            let without_cleaning =
                sqlx::query("SELECT * FROM app.site_bookings_without_cleaning($1)")
                    .bind(MOST_LISTED)
                    .fetch_all(&mut *tx)
                    .await?
                    .iter()
                    .map(unclear)
                    .collect::<Result<Vec<_>, sqlx::Error>>()?;
            tx.commit().await?;
            Ok(Some(TeamView {
                disputes,
                without_cleaning,
            }))
        }
        .await
        .map_err(failed("list site booking disputes"))?
        .ok_or(Error::NotFound)
    }
}
