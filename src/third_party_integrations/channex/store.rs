use async_trait::async_trait;
use sqlx::PgPool;
use uuid::Uuid;

use super::{ChannelProperty, ChannelStore, Error, Revision};
use crate::db;

#[derive(Clone)]
pub struct PostgresChannelStore {
    pool: PgPool,
}

impl PostgresChannelStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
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
            "SELECT app.record_channel_booking_revision($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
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
        .fetch_one(&self.pool)
        .await
        .map_err(failed)
    }
}
