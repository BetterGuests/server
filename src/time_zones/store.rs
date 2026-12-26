use async_trait::async_trait;
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::{BackfillStore, Error, ListingZone, Move};

#[derive(Clone)]
pub struct PostgresTimeZoneStore {
    pool: PgPool,
}

impl PostgresTimeZoneStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    async fn require_database_admin(&self) -> Result<(), Error> {
        let bypasses: bool = sqlx::query_scalar(
            "SELECT rolsuper OR rolbypassrls FROM pg_roles WHERE rolname = current_user",
        )
        .fetch_one(&self.pool)
        .await
        .map_err(|error| Error::Database("check database role", error))?;
        if !bypasses {
            return Err(Error::NotDatabaseAdmin);
        }
        Ok(())
    }
}

#[async_trait]
impl BackfillStore for PostgresTimeZoneStore {
    async fn listings_on_zone(&self, zone: &str) -> Result<Vec<ListingZone>, Error> {
        self.require_database_admin().await?;
        let rows = sqlx::query(
            "SELECT l.id, l.city, COALESCE(l.region, '') AS region, l.latitude, l.longitude,
		        EXISTS (SELECT 1 FROM app.listing_arrival_guides g WHERE g.listing_id = l.id) AS has_arrival_guide,
		        (SELECT count(*) FROM app.bookings b
		          WHERE b.listing_id = l.id AND b.status IN ('awaiting_payment', 'requested', 'pending', 'confirmed')
		            AND b.ends_on >= current_date) AS open_bookings
		 FROM app.listings l
		 WHERE l.time_zone = $1
		 ORDER BY l.created_at, l.id",
        )
        .bind(zone)
        .fetch_all(&self.pool)
        .await
        .map_err(|error| Error::Database("query listings", error))?;
        rows.iter()
            .map(scan_listing)
            .collect::<Result<_, _>>()
            .map_err(|error| Error::Database("read listings", error))
    }

    async fn move_listings(&self, from: &str, moves: &[Move]) -> Result<Vec<Uuid>, Error> {
        self.require_database_admin().await?;
        let ids: Vec<Uuid> = moves.iter().map(|moved| moved.listing.id).collect();
        let zones: Vec<&str> = moves.iter().map(|moved| moved.zone.as_str()).collect();
        sqlx::query_scalar(
            "UPDATE app.listings AS l SET time_zone = moved.zone, updated_at = now()
		 FROM unnest($1::uuid[], $2::text[]) AS moved(id, zone)
		 WHERE l.id = moved.id AND l.time_zone = $3
		   AND NOT EXISTS (SELECT 1 FROM app.listing_arrival_guides g WHERE g.listing_id = l.id)
		 RETURNING l.id",
        )
        .bind(ids)
        .bind(zones)
        .bind(from)
        .fetch_all(&self.pool)
        .await
        .map_err(|error| Error::Database("update listing time zones", error))
    }
}

fn scan_listing(row: &PgRow) -> Result<ListingZone, sqlx::Error> {
    Ok(ListingZone {
        id: row.try_get(0)?,
        city: row.try_get(1)?,
        region: row.try_get(2)?,
        latitude: row.try_get(3)?,
        longitude: row.try_get(4)?,
        has_arrival_guide: row.try_get(5)?,
        open_bookings: row.try_get(6)?,
    })
}
