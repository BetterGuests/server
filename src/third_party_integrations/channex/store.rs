use async_trait::async_trait;
use chrono::NaiveDate;
use sqlx::PgPool;
use uuid::Uuid;

use super::{
    ChannelProperty, ChannelStore, Claimed, ClaimedCalendar, Error, ListingFacts, Night, Revision,
};
use crate::db;

#[derive(Clone)]
pub struct PostgresChannelStore {
    pool: PgPool,
}

impl PostgresChannelStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    async fn claim(
        &self,
        listing_id: Option<Uuid>,
        most_changed: usize,
        most_checked: usize,
    ) -> Result<Claimed, Error> {
        let limit = |count: usize| i32::try_from(count).unwrap_or(i32::MAX);
        let rows: Vec<ClaimRow> =
            sqlx::query_as("SELECT * FROM app.claim_channel_calendars($1, $2, $3)")
                .bind(listing_id)
                .bind(limit(most_changed))
                .bind(limit(most_checked))
                .fetch_all(&self.pool)
                .await
                .map_err(failed)?;
        Ok(Claimed {
            checked: rows.len(),
            changed: rows.into_iter().filter_map(ClaimRow::changed).collect(),
        })
    }
}

#[derive(sqlx::FromRow)]
struct ClaimRow {
    claimed_listing: Uuid,
    claimed_property: String,
    claimed_room_type: String,
    claimed_rate_plan: String,
    claimed_lease: Option<Uuid>,
    held: bool,
    fingerprint: String,
    nights: Option<Vec<NaiveDate>>,
    sellable: Option<Vec<bool>>,
    prices_cents: Option<Vec<Option<i32>>>,
}

impl ClaimRow {
    fn changed(self) -> Option<ClaimedCalendar> {
        let nights = self
            .nights?
            .into_iter()
            .zip(self.sellable?)
            .zip(self.prices_cents?)
            .map(|((date, sellable), price_cents)| Night {
                date,
                sellable,
                price_cents: price_cents.map(i64::from),
            })
            .collect();
        Some(ClaimedCalendar {
            listing_id: self.claimed_listing,
            lease: self.claimed_lease?,
            held: self.held,
            fingerprint: self.fingerprint,
            property: ChannelProperty {
                property_id: self.claimed_property,
                room_type_id: self.claimed_room_type,
                rate_plan_id: self.claimed_rate_plan,
            },
            nights,
        })
    }
}

fn failed(error: sqlx::Error) -> Error {
    Error::Other(error.into())
}

#[async_trait]
impl ChannelStore for PostgresChannelStore {
    async fn property_for(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
    ) -> Result<Option<ChannelProperty>, Error> {
        let mut tx = db::user_tx(&self.pool, host_id).await.map_err(failed)?;
        let row: Option<(String, String, String)> = sqlx::query_as(
            "
			SELECT property_id, room_type_id, rate_plan_id FROM app.listing_channel_properties
			WHERE listing_id = $1 AND host_id = $2",
        )
        .bind(listing_id)
        .bind(host_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(failed)?;
        tx.commit().await.map_err(failed)?;
        Ok(row.map(
            |(property_id, room_type_id, rate_plan_id)| ChannelProperty {
                property_id,
                room_type_id,
                rate_plan_id,
            },
        ))
    }

    async fn link(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        property: &ChannelProperty,
    ) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, host_id).await.map_err(failed)?;
        let linked = sqlx::query(
            "
			INSERT INTO app.listing_channel_properties
				(listing_id, host_id, property_id, room_type_id, rate_plan_id)
			SELECT l.id, l.host_id, $3, $4, $5 FROM app.listings l
			WHERE l.id = $1 AND l.host_id = $2
			ON CONFLICT (listing_id) DO NOTHING",
        )
        .bind(listing_id)
        .bind(host_id)
        .bind(&property.property_id)
        .bind(&property.room_type_id)
        .bind(&property.rate_plan_id)
        .execute(&mut *tx)
        .await
        .map_err(failed)?
        .rows_affected();
        tx.commit().await.map_err(failed)?;
        if linked == 0 {
            return Err(Error::ListingNotFound);
        }
        Ok(())
    }

    async fn record(&self, revision: &Revision) -> Result<bool, Error> {
        sqlx::query_scalar(
            "SELECT app.record_channel_booking_revision($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
        )
        .bind(&revision.property_id)
        .bind(&revision.id)
        .bind(&revision.booking_id)
        .bind(revision.status.as_str())
        .bind(&revision.channel)
        .bind(&revision.reservation_code)
        .bind(revision.arrival)
        .bind(revision.departure)
        .bind(revision.amount_cents)
        .bind(&revision.currency)
        .bind(revision.adults)
        .bind(revision.children)
        .bind(revision.infants)
        .bind(revision.revised_at)
        .fetch_one(&self.pool)
        .await
        .map_err(failed)
    }

    async fn hold(&self, property_id: &str, revision_id: &str) -> Result<(), Error> {
        sqlx::query("SELECT app.hold_channel_property($1, $2)")
            .bind(property_id)
            .bind(revision_id)
            .execute(&self.pool)
            .await
            .map_err(failed)?;
        Ok(())
    }

    async fn facts(&self, host_id: Uuid, listing_id: Uuid) -> Result<ListingFacts, Error> {
        let mut tx = db::user_tx(&self.pool, host_id).await.map_err(failed)?;
        let row: Option<(String, String, String, String, i32, i32, bool)> = sqlx::query_as(
            "
			SELECT title, city, country_code, time_zone, max_guests, coalesce(nightly_price_cents, 0),
			       EXISTS (
			           SELECT 1 FROM app.listing_pms_properties m
			           JOIN app.host_pms_connections h ON h.host_id = m.host_id AND h.provider = m.provider
			           WHERE m.listing_id = l.id
			       )
			FROM app.listings l WHERE id = $1 AND host_id = $2 AND archived_at IS NULL",
        )
        .bind(listing_id)
        .bind(host_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(failed)?;
        tx.commit().await.map_err(failed)?;
        let (title, city, country_code, time_zone, max_guests, nightly_cents, managed_elsewhere) =
            row.ok_or(Error::ListingNotFound)?;
        Ok(ListingFacts {
            title,
            city,
            country_code,
            time_zone,
            max_guests: max_guests.into(),
            nightly_cents: nightly_cents.into(),
            managed_elsewhere,
        })
    }

    async fn claim_calendar(&self, listing_id: Uuid) -> Result<Option<ClaimedCalendar>, Error> {
        Ok(self.claim(Some(listing_id), 1, 1).await?.changed.pop())
    }

    async fn claim_changed_calendars(
        &self,
        most_changed: usize,
        most_checked: usize,
    ) -> Result<Claimed, Error> {
        self.claim(None, most_changed, most_checked).await
    }

    async fn finish_calendar(
        &self,
        calendar: &ClaimedCalendar,
        delivered: bool,
    ) -> Result<(), Error> {
        sqlx::query("SELECT app.finish_channel_calendar($1, $2, $3)")
            .bind(calendar.listing_id)
            .bind(calendar.lease)
            .bind(delivered.then_some(&calendar.fingerprint))
            .execute(&self.pool)
            .await
            .map_err(failed)?;
        Ok(())
    }
}
