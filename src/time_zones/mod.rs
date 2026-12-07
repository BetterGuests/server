mod backfill;
mod service;
mod store;

use async_trait::async_trait;
use uuid::Uuid;

pub use crate::listings::TimeZoneFinder as Locator;
pub use backfill::TimeZoneBackfillService;
pub use service::TimeZoneService;
pub use store::PostgresTimeZoneStore;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("connect as the database admin: row security hides listings from this role")]
    NotDatabaseAdmin,
    #[error("{0}: {1}")]
    Database(&'static str, #[source] sqlx::Error),
}

#[async_trait]
pub trait BackfillStore: Send + Sync {
    async fn listings_on_zone(&self, zone: &str) -> Result<Vec<ListingZone>, Error>;
    async fn move_listings(&self, from: &str, moves: &[Move]) -> Result<Vec<Uuid>, Error>;
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ListingZone {
    pub id: Uuid,
    pub city: String,
    pub region: String,
    pub latitude: f64,
    pub longitude: f64,
    pub has_arrival_guide: bool,
    pub open_bookings: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Move {
    pub listing: ListingZone,
    pub zone: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct BackfillReport {
    pub checked: usize,
    pub ready: Vec<Move>,
    pub host_must_check: Vec<Move>,
    pub unsupported: Vec<ListingZone>,
    pub changed: Vec<Uuid>,
}

#[cfg(test)]
mod tests;
