mod client;
mod http;
mod service;
mod store;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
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
    #[error("this place is already kept in step by Hospitable, so list it on other sites there")]
    ManagedElsewhere,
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
    pub managed_elsewhere: bool,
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
    pub amount_cents: Option<i64>,
    pub currency: Option<String>,
    pub adults: i32,
    pub children: i32,
    pub infants: i32,
    pub revised_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Night {
    pub date: NaiveDate,
    pub sellable: bool,
    pub price_cents: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimedCalendar {
    pub listing_id: Uuid,
    pub lease: Uuid,
    pub held: bool,
    pub fingerprint: String,
    pub property: ChannelProperty,
    pub nights: Vec<Night>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Claimed {
    pub checked: usize,
    pub changed: Vec<ClaimedCalendar>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Unreadable {
    pub revision_id: String,
    pub property_id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Feed {
    pub revisions: Vec<Revision>,
    pub unreadable: Vec<Unreadable>,
    pub complete: bool,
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
        nights: &[Night],
    ) -> Result<(), Error>;
    async fn set_rates(&self, property: &ChannelProperty, nights: &[Night]) -> Result<(), Error>;
    async fn revision(&self, revision_id: &str) -> Result<Revision, Error>;
    async fn unacknowledged(&self) -> Result<Feed, Error>;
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
    async fn hold(&self, property_id: &str, revision_id: &str) -> Result<(), Error>;
    async fn facts(&self, host_id: Uuid, listing_id: Uuid) -> Result<ListingFacts, Error>;
    async fn claim_calendar(&self, listing_id: Uuid) -> Result<Option<ClaimedCalendar>, Error>;
    async fn claim_changed_calendars(
        &self,
        most_changed: usize,
        most_checked: usize,
    ) -> Result<Claimed, Error>;
    async fn finish_calendar(
        &self,
        calendar: &ClaimedCalendar,
        delivered: bool,
    ) -> Result<(), Error>;
}

#[cfg(test)]
mod tests;
