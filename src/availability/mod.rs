mod http;
mod service;
mod store;

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use serde::Serialize;
use uuid::Uuid;

pub use http::list_booked_dates;
pub use service::AvailabilityService;
pub use store::PostgresAvailabilityStore;

const MAX_BOOKED_RANGES: i32 = 500;
const WESTERNMOST_OFFSET: TimeDelta = TimeDelta::hours(-12);

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct BookedRange {
    pub starts_on: String,
    pub ends_on: String,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("listing not found")]
    ListingNotFound,
    #[error("{0}: {1}")]
    Database(&'static str, #[source] sqlx::Error),
}

#[async_trait]
pub trait Store: Send + Sync {
    async fn booked_ranges(
        &self,
        listing_id: Uuid,
        earliest_checkout: DateTime<Utc>,
        limit: i32,
    ) -> Result<Vec<BookedRange>, Error>;
}

#[async_trait]
pub trait Reader: Send + Sync {
    async fn booked_ranges(&self, listing_id: Uuid) -> Result<Vec<BookedRange>, Error>;
}

#[cfg(test)]
mod tests;
