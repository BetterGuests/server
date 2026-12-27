use chrono::{DateTime, NaiveDate, Utc};
use sqlx::postgres::{PgArguments, PgRow};
use sqlx::query::Query;
use sqlx::{PgPool, Postgres, Row};
use uuid::Uuid;

use super::{Error, Reservation};
use crate::db;

const MOVED_ON_SQLSTATE: &str = "BG002";
const NO_DATA_FOUND_SQLSTATE: &str = "P0002";
const UNIQUE_VIOLATION_SQLSTATE: &str = "23505";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DateRange {
    pub starts_on: NaiveDate,
    pub ends_on: NaiveDate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkedPlace {
    pub host_id: Uuid,
    pub place_id: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClaimedPlace {
    pub listing_id: Uuid,
    pub host_id: Uuid,
    pub place_id: i64,
    pub lease: Uuid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendState {
    Sending,
    Sent,
    Refused,
    Cancelled,
    Dropped,
}

impl SendState {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "sending" => Some(Self::Sending),
            "sent" => Some(Self::Sent),
            "refused" => Some(Self::Refused),
            "cancelled" => Some(Self::Cancelled),
            "dropped" => Some(Self::Dropped),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimedSend {
    pub booking_id: Uuid,
    pub lease: Uuid,
    pub state: SendState,
    pub place_id: i64,
    pub place_connected: bool,
    pub send_key: String,
    pub key_expired: bool,
    pub asked_at: Option<DateTime<Utc>>,
    pub asked_long_ago: bool,
    pub surely_made: bool,
    pub reservation_id: Option<i64>,
    pub cancel_due: bool,
    pub cancelled_before: bool,
    pub booking_status: String,
    pub listing_id: Uuid,
    pub guest_id: Uuid,
    pub dates: DateRange,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockedDates {
    pub by_repull: bool,
    pub by_others: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendClaim {
    NeverSaved,
    Busy,
    Yes(Box<ClaimedSend>),
}

fn failed(action: &'static str) -> impl FnOnce(sqlx::Error) -> Error {
    move |source| match db::error_code(&source).as_deref() {
        Some(MOVED_ON_SQLSTATE) => Error::MovedOn,
        Some(NO_DATA_FOUND_SQLSTATE) => Error::NothingToChange,
        _ => Error::Database { action, source },
    }
}

fn send_from(booking_id: Uuid, lease: Uuid, row: &PgRow) -> Result<SendClaim, sqlx::Error> {
    let outcome: String = row.try_get("outcome")?;
    if outcome == "busy" {
        return Ok(SendClaim::Busy);
    }
    let state: String = row.try_get("send_state")?;
    let state = SendState::parse(&state)
        .ok_or_else(|| sqlx::Error::Decode(format!("unknown send state {state:?}").into()))?;
    Ok(SendClaim::Yes(Box::new(ClaimedSend {
        booking_id,
        lease,
        state,
        place_id: row.try_get("place_id")?,
        place_connected: row.try_get("place_connected")?,
        send_key: row.try_get("send_key")?,
        key_expired: row.try_get("key_expired")?,
        asked_at: row.try_get("asked_at")?,
        asked_long_ago: row.try_get("asked_long_ago")?,
        surely_made: row.try_get("surely_made")?,
        reservation_id: row.try_get("reservation_id")?,
        cancel_due: row.try_get("cancel_due")?,
        cancelled_before: row.try_get("cancelled_before")?,
        booking_status: row.try_get("booking_status")?,
        listing_id: row.try_get("listing_id")?,
        guest_id: row.try_get("guest_id")?,
        dates: DateRange {
            starts_on: row.try_get("starts_on")?,
            ends_on: row.try_get("ends_on")?,
        },
    })))
}

#[derive(Clone)]
pub struct PostgresStore {
    pool: PgPool,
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

    pub async fn link_place(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        place_id: i64,
        connected: bool,
    ) -> Result<(), Error> {
        async {
            let mut tx = db::user_tx(&self.pool, host_id).await?;
            sqlx::query("SELECT app.link_repull_place($1, $2, $3)")
                .bind(listing_id)
                .bind(place_id)
                .bind(connected)
                .execute(&mut *tx)
                .await?;
            tx.commit().await
        }
        .await
        .map_err(|error| match db::error_code(&error).as_deref() {
            Some(UNIQUE_VIOLATION_SQLSTATE) => Error::PlaceAlreadyLinked,
            _ => failed("link Repull place")(error),
        })
    }

    pub async fn linked_places(&self, host_id: Uuid) -> Result<Vec<i64>, Error> {
        async {
            let mut tx = db::user_tx(&self.pool, host_id).await?;
            let linked = sqlx::query_scalar("SELECT place_id FROM app.repull_places WHERE host_id = $1")
                .bind(host_id)
                .fetch_all(&mut *tx)
                .await?;
            tx.commit().await?;
            Ok(linked)
        }
        .await
        .map_err(failed("list linked Repull places"))
    }

    pub async fn place_of(&self, listing_id: Uuid) -> Result<Option<LinkedPlace>, Error> {
        async {
            sqlx::query("SELECT host_id, place_id FROM app.repull_place_of($1)")
                .bind(listing_id)
                .fetch_optional(&self.pool)
                .await?
                .map(|row| {
                    Ok(LinkedPlace {
                        host_id: row.try_get(0)?,
                        place_id: row.try_get(1)?,
                    })
                })
                .transpose()
        }
        .await
        .map_err(failed("read Repull place"))
    }

    pub async fn claim_place(&self, listing_id: Uuid) -> Result<Option<ClaimedPlace>, Error> {
        let claimed = self.claim_places(Some(listing_id), Utc::now(), 1).await?;
        Ok(claimed.into_iter().next())
    }

    pub async fn claim_due_places(
        &self,
        not_checked_since: DateTime<Utc>,
        batch_size: i32,
    ) -> Result<Vec<ClaimedPlace>, Error> {
        self.claim_places(None, not_checked_since, batch_size).await
    }

    async fn claim_places(
        &self,
        only_listing: Option<Uuid>,
        not_checked_since: DateTime<Utc>,
        batch_size: i32,
    ) -> Result<Vec<ClaimedPlace>, Error> {
        async {
            sqlx::query(
                "SELECT claimed_listing, claimed_host, claimed_place, claimed_lease
                 FROM app.claim_repull_places($1, $2, $3)",
            )
            .bind(only_listing)
            .bind(not_checked_since)
            .bind(batch_size)
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(|row| {
                Ok(ClaimedPlace {
                    listing_id: row.try_get(0)?,
                    host_id: row.try_get(1)?,
                    place_id: row.try_get(2)?,
                    lease: row.try_get(3)?,
                })
            })
            .collect::<Result<Vec<_>, sqlx::Error>>()
        }
        .await
        .map_err(failed("claim Repull places"))
    }

    pub async fn replace_blocks(
        &self,
        place: &ClaimedPlace,
        closed: &[DateRange],
    ) -> Result<(), Error> {
        self.swap_blocks(place, closed, false).await
    }

    pub async fn close_inactive_place(
        &self,
        place: &ClaimedPlace,
        closed: &[DateRange],
    ) -> Result<(), Error> {
        self.swap_blocks(place, closed, true).await
    }

    async fn swap_blocks(
        &self,
        place: &ClaimedPlace,
        closed: &[DateRange],
        place_inactive: bool,
    ) -> Result<(), Error> {
        let starts: Vec<NaiveDate> = closed.iter().map(|range| range.starts_on).collect();
        let ends: Vec<NaiveDate> = closed.iter().map(|range| range.ends_on).collect();
        let query = sqlx::query("SELECT app.replace_repull_blocks($1, $2, $3, $4, $5)")
            .bind(place.listing_id)
            .bind(place.lease)
            .bind(starts)
            .bind(ends)
            .bind(place_inactive);
        self.change("replace Repull blocks", query).await
    }

    pub async fn record_sync_failure(
        &self,
        place: &ClaimedPlace,
        problem: &str,
    ) -> Result<(), Error> {
        let query = sqlx::query("SELECT app.record_repull_sync_failure($1, $2, $3)")
            .bind(place.listing_id)
            .bind(place.lease)
            .bind(problem);
        self.change("record Repull sync failure", query).await
    }

    pub async fn ask_sync(&self, listing_id: Uuid) -> Result<(), Error> {
        let query = sqlx::query("SELECT app.ask_repull_sync($1)").bind(listing_id);
        self.change("ask for Repull sync", query).await
    }

    pub async fn receive_event(
        &self,
        event_id: &str,
        event_type: &str,
        place_id: Option<i64>,
    ) -> Result<Option<Uuid>, Error> {
        sqlx::query_scalar("SELECT app.receive_repull_event($1, $2, $3)")
            .bind(event_id)
            .bind(event_type)
            .bind(place_id)
            .fetch_one(&self.pool)
            .await
            .map_err(failed("save Repull event"))
    }

    pub async fn own_stays(&self, listing_id: Uuid) -> Result<Vec<DateRange>, Error> {
        async {
            sqlx::query("SELECT starts_on, ends_on FROM app.repull_own_stays($1)")
                .bind(listing_id)
                .fetch_all(&self.pool)
                .await?
                .iter()
                .map(|row| {
                    Ok(DateRange {
                        starts_on: row.try_get(0)?,
                        ends_on: row.try_get(1)?,
                    })
                })
                .collect::<Result<Vec<_>, sqlx::Error>>()
        }
        .await
        .map_err(failed("read stays sent to Repull"))
    }

    pub async fn save_send(&self, booking_id: Uuid) -> Result<(), Error> {
        let query = sqlx::query("SELECT app.save_repull_send($1)").bind(booking_id);
        self.change("save Repull send", query).await
    }

    pub async fn claim_send(&self, booking_id: Uuid) -> Result<SendClaim, Error> {
        let lease = Uuid::new_v4();
        async {
            sqlx::query("SELECT * FROM app.claim_repull_send($1, $2)")
                .bind(booking_id)
                .bind(lease)
                .fetch_optional(&self.pool)
                .await?
                .map_or(Ok(SendClaim::NeverSaved), |row| {
                    send_from(booking_id, lease, &row)
                })
        }
        .await
        .map_err(failed("claim Repull send"))
    }

    pub async fn blocked_dates(&self, booking_id: Uuid) -> Result<BlockedDates, Error> {
        async {
            let row = sqlx::query("SELECT by_repull, by_others FROM app.repull_dates_blocked($1)")
                .bind(booking_id)
                .fetch_one(&self.pool)
                .await?;
            Ok(BlockedDates {
                by_repull: row.try_get(0)?,
                by_others: row.try_get(1)?,
            })
        }
        .await
        .map_err(failed("read blocked dates"))
    }

    pub async fn leftovers(&self, booking_id: Uuid) -> Result<Vec<Uuid>, Error> {
        sqlx::query_scalar("SELECT leftover_booking FROM app.repull_leftovers($1)")
            .bind(booking_id)
            .fetch_all(&self.pool)
            .await
            .map_err(failed("list our unfinished Repull bookings"))
    }

    pub async fn unused_reservations(&self, candidates: &[i64]) -> Result<Vec<i64>, Error> {
        sqlx::query_scalar("SELECT unused FROM app.unused_repull_reservations($1)")
            .bind(candidates)
            .fetch_all(&self.pool)
            .await
            .map_err(failed("compare Repull bookings"))
    }

    pub async fn mark_asked(&self, send: &ClaimedSend) -> Result<(), Error> {
        let query = sqlx::query("SELECT app.mark_repull_asked($1, $2)")
            .bind(send.booking_id)
            .bind(send.lease);
        self.change("mark Repull as asked", query).await
    }

    pub async fn take_back_ask(
        &self,
        send: &ClaimedSend,
        asked_before: Option<DateTime<Utc>>,
    ) -> Result<(), Error> {
        let query = sqlx::query("SELECT app.take_back_repull_ask($1, $2, $3)")
            .bind(send.booking_id)
            .bind(send.lease)
            .bind(asked_before);
        self.change("take back the Repull ask", query).await
    }

    pub async fn mark_surely_made(&self, send: &ClaimedSend) -> Result<(), Error> {
        let query = sqlx::query("SELECT app.mark_repull_surely_made($1, $2)")
            .bind(send.booking_id)
            .bind(send.lease);
        self.change("mark the Repull booking as made", query).await
    }

    pub async fn renew_key(&self, send: &ClaimedSend) -> Result<String, Error> {
        sqlx::query_scalar("SELECT app.renew_repull_send_key($1, $2)")
            .bind(send.booking_id)
            .bind(send.lease)
            .fetch_one(&self.pool)
            .await
            .map_err(failed("renew Repull key"))
    }

    pub async fn record_sent(&self, send: &ClaimedSend, reservation_id: i64) -> Result<(), Error> {
        let query = sqlx::query("SELECT app.record_repull_sent($1, $2, $3)")
            .bind(send.booking_id)
            .bind(send.lease)
            .bind(reservation_id);
        self.change("record Repull booking", query).await
    }

    pub async fn save_numbers(&self, booking_id: Uuid, there: &Reservation) -> Result<(), Error> {
        let query = sqlx::query("SELECT app.save_repull_numbers($1, $2, $3, $4)")
            .bind(booking_id)
            .bind(there.id)
            .bind(there.confirmation_code.as_deref())
            .bind(there.pms_reservation_id.as_deref());
        self.change("save Repull booking numbers", query).await
    }

    pub async fn pays_here(&self, booking_id: Uuid) -> Result<bool, Error> {
        sqlx::query_scalar("SELECT app.repull_booking_pays_here($1)")
            .bind(booking_id)
            .fetch_one(&self.pool)
            .await
            .map_err(failed("read who takes the guest's payment"))
    }

    pub async fn ask_site_looks(
        &self,
        place_id: i64,
        reservation_id: Option<i64>,
        check_in: Option<NaiveDate>,
    ) -> Result<(), Error> {
        let query = sqlx::query("SELECT app.ask_site_booking_looks($1, $2, $3)")
            .bind(place_id)
            .bind(reservation_id)
            .bind(check_in);
        self.change("look at bookings on host sites", query).await
    }

    pub async fn record_refused(&self, send: &ClaimedSend, reason: &str) -> Result<(), Error> {
        let query = sqlx::query("SELECT app.record_repull_refused($1, $2, $3)")
            .bind(send.booking_id)
            .bind(send.lease)
            .bind(reason);
        self.change("record Repull refusal", query).await
    }

    pub async fn ask_cancel(&self, booking_id: Uuid) -> Result<bool, Error> {
        sqlx::query_scalar("SELECT app.ask_repull_cancel($1)")
            .bind(booking_id)
            .fetch_one(&self.pool)
            .await
            .map_err(failed("ask for Repull cancel"))
    }

    pub async fn drop_send(&self, send: &ClaimedSend) -> Result<(), Error> {
        let query = sqlx::query("SELECT app.drop_repull_send($1, $2)")
            .bind(send.booking_id)
            .bind(send.lease);
        self.change("drop Repull send", query).await
    }

    pub async fn record_cancelled(&self, send: &ClaimedSend) -> Result<(), Error> {
        let query = sqlx::query("SELECT app.record_repull_cancelled($1, $2)")
            .bind(send.booking_id)
            .bind(send.lease);
        self.change("record Repull cancel", query).await
    }

    pub async fn try_again_later(&self, send: &ClaimedSend, problem: &str) -> Result<(), Error> {
        let query = sqlx::query("SELECT app.free_repull_send($1, $2, $3)")
            .bind(send.booking_id)
            .bind(send.lease)
            .bind(problem);
        self.change("free Repull send", query).await
    }

    pub async fn sends_due(&self, batch_size: i32) -> Result<Vec<Uuid>, Error> {
        sqlx::query_scalar("SELECT due_booking FROM app.repull_sends_due($1)")
            .bind(batch_size)
            .fetch_all(&self.pool)
            .await
            .map_err(failed("list Repull sends to work on"))
    }
}
