mod client;
mod http;
mod service;
mod store;

use async_trait::async_trait;
use chrono::NaiveDate;
use serde::Serialize;
use uuid::Uuid;

pub use client::{ChannexClient, STAGING_ADDRESS};
pub use http::{ChannelApi, channel_status, connect_listing, webhook};
pub use service::{ChannelService, Delivery, Settings, settings_from_lookup};
pub use store::PostgresChannelStore;

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

pub const CURRENCY: &str = "USD";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("listing not found")]
    ListingNotFound,
    #[error("set a nightly price before listing this place on other sites")]
    PriceMissing,
    #[error("the channel manager refused our key")]
    Refused,
    #[error("the channel manager could not accept that: {0}")]
    Invalid(String),
    #[error("the channel manager has no such record")]
    NotFound,
    #[error("the channel manager did not answer, try again")]
    Unavailable,
    #[error("{0}")]
    Other(#[source] BoxError),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListingFacts {
    pub title: String,
    pub city: String,
    pub country_code: String,
    pub time_zone: String,
    pub max_guests: i64,
    pub nightly_cents: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ChannelProperty {
    pub property_id: String,
    pub room_type_id: String,
    pub rate_plan_id: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RevisionStatus {
    #[default]
    New,
    Modified,
    Cancelled,
}

impl RevisionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::New => "new",
            Self::Modified => "modified",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Revision {
    pub id: String,
    pub booking_id: String,
    pub property_id: String,
    pub status: RevisionStatus,
    pub channel: String,
    pub reservation_code: String,
    pub arrival: NaiveDate,
    pub departure: NaiveDate,
    pub amount_cents: i64,
    pub currency: String,
    pub adults: i32,
    pub children: i32,
    pub infants: i32,
}

#[async_trait]
pub trait ChannelManager: Send + Sync {
    async fn create_property(&self, listing: &ListingFacts) -> Result<String, Error>;
    async fn create_room_type(
        &self,
        property_id: &str,
        listing: &ListingFacts,
    ) -> Result<String, Error>;
    async fn create_rate_plan(
        &self,
        property_id: &str,
        room_type_id: &str,
        listing: &ListingFacts,
    ) -> Result<String, Error>;
    async fn set_availability(
        &self,
        property: &ChannelProperty,
        from: NaiveDate,
        to: NaiveDate,
        units: i64,
    ) -> Result<(), Error>;
    async fn set_rate(
        &self,
        property: &ChannelProperty,
        from: NaiveDate,
        to: NaiveDate,
        cents: i64,
    ) -> Result<(), Error>;
    async fn revision(&self, revision_id: &str) -> Result<Revision, Error>;
    async fn unacknowledged(&self) -> Result<Vec<Revision>, Error>;
    async fn acknowledge(&self, revision_id: &str) -> Result<(), Error>;
}

#[async_trait]
pub trait ChannelStore: Send + Sync {
    async fn property_for(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
    ) -> Result<Option<ChannelProperty>, Error>;
    async fn link(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        property: &ChannelProperty,
    ) -> Result<(), Error>;
    async fn record(&self, revision: &Revision) -> Result<bool, Error>;
}

#[async_trait]
pub trait Listings: Send + Sync {
    async fn facts(&self, host_id: Uuid, listing_id: Uuid) -> Result<ListingFacts, Error>;
}

#[cfg(test)]
mod tests;
