mod fetch;
mod host_blocks;
mod http;
mod ical;
mod service;
mod store;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use serde::Serialize;
use std::time::Duration;
use uuid::Uuid;

use crate::web;

pub use fetch::WebFetcher;
pub use http::{
    add_calendar_feed, block_calendar_dates, calendar_overview, export_calendar,
    refresh_calendar_feed, remove_calendar_feed, reset_calendar_link, unblock_calendar_dates,
};
pub use service::CalendarService;
pub use store::PostgresCalendarStore;

pub const CALENDAR_FETCH_DEADLINE: Duration = Duration::from_secs(10);

const MAX_FEEDS_PER_LISTING: usize = 10;
const MAX_NAME_LENGTH: usize = 60;
const MAX_ADDRESS_LENGTH: usize = 2000;
const MAX_FEED_BYTES: usize = 2 << 20;
const MAX_BLOCKS_PER_FEED: usize = 1000;
const HORIZON_YEARS: i32 = 2;
const TOKEN_BYTES: usize = 32;
const SYNC_INTERVAL: TimeDelta = TimeDelta::minutes(15);
const SWEEP_INTERVAL: Duration = Duration::from_secs(60);
const SWEEP_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const SYNC_BATCH: i32 = 25;
const PARALLEL_SYNCS: usize = 5;
const WESTERNMOST_OFFSET: TimeDelta = TimeDelta::hours(-12);
const OWN_EVENT_SUFFIX: &str = "@better-guests.com";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Feed {
    pub id: Uuid,
    pub name: String,
    pub url: String,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "web::rfc3339_option"
    )]
    pub last_synced_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub last_error: String,
    pub blocked_nights: i64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Range {
    pub starts_on: NaiveDate,
    pub ends_on: NaiveDate,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Block {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub feed_name: String,
    pub starts_on: String,
    pub ends_on: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Overview {
    pub export_token: String,
    pub feeds: Vec<Feed>,
    pub blocks: Vec<Block>,
    pub conflicts: Vec<Block>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reservation {
    pub id: Uuid,
    pub starts_on: NaiveDate,
    pub ends_on: NaiveDate,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DueFeed {
    pub id: Uuid,
    pub listing_id: Uuid,
    pub host_id: Uuid,
    pub url: String,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("listing not found")]
    ListingNotFound,
    #[error("calendar not found")]
    FeedNotFound,
    #[error("calendar link not found")]
    CalendarUnknown,
    #[error("name the calendar in 60 characters or fewer")]
    InvalidName,
    #[error("paste a calendar link that starts with https or webcal")]
    InvalidAddress,
    #[error("that is this app's own calendar link, paste the one from the other site")]
    OwnCalendar,
    #[error("that calendar is already connected")]
    DuplicateFeed,
    #[error("a listing can connect up to 10 calendars")]
    TooManyFeeds,
    #[error("we could not open that calendar link")]
    Unreachable,
    #[error("that link is not a calendar we can read")]
    NotACalendar,
    #[error("that calendar is too large")]
    TooLarge,
    #[error("pick dates from today up to two years ahead")]
    InvalidDates,
    #[error("a booking is already on those dates")]
    DatesBooked,
    #[error("you already blocked some of those dates")]
    AlreadyBlocked,
    #[error("blocked dates not found")]
    BlockNotFound,
    #[error("{0}: {1}")]
    Database(&'static str, #[source] sqlx::Error),
}

#[async_trait]
pub trait Store: Send + Sync {
    async fn overview(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        new_token: &str,
        today: NaiveDate,
    ) -> Result<Overview, Error>;
    async fn replace_token(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        token: &str,
    ) -> Result<(), Error>;
    async fn add_feed(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        feed: &Feed,
        blocks: &[Range],
        synced_at: DateTime<Utc>,
    ) -> Result<(), Error>;
    async fn feed(&self, host_id: Uuid, listing_id: Uuid, feed_id: Uuid) -> Result<Feed, Error>;
    async fn remove_feed(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        feed_id: Uuid,
    ) -> Result<(), Error>;
    async fn add_host_block(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        dates: Range,
    ) -> Result<(), Error>;
    async fn remove_host_block(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        block_id: Uuid,
    ) -> Result<(), Error>;
    async fn replace_blocks(
        &self,
        due: &DueFeed,
        blocks: &[Range],
        synced_at: DateTime<Utc>,
    ) -> Result<(), Error>;
    async fn record_failure(
        &self,
        due: &DueFeed,
        reason: &str,
        attempted_at: DateTime<Utc>,
    ) -> Result<(), Error>;
    async fn claim_due(
        &self,
        not_attempted_since: DateTime<Utc>,
        limit: i32,
    ) -> Result<Vec<DueFeed>, Error>;
    async fn export(
        &self,
        token: &str,
        earliest_checkout: NaiveDate,
    ) -> Result<Vec<Reservation>, Error>;
}

#[async_trait]
pub trait Fetcher: Send + Sync {
    async fn fetch(&self, address: &str) -> Result<Vec<u8>, Error>;
}

#[async_trait]
pub trait Manager: Send + Sync {
    async fn overview(&self, host_id: Uuid, listing_id: Uuid) -> Result<Overview, Error>;
    async fn add_feed(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        name: &str,
        address: &str,
    ) -> Result<Overview, Error>;
    async fn refresh(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        feed_id: Uuid,
    ) -> Result<Overview, Error>;
    async fn remove_feed(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        feed_id: Uuid,
    ) -> Result<Overview, Error>;
    async fn reset_link(&self, host_id: Uuid, listing_id: Uuid) -> Result<Overview, Error>;
    async fn block(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        starts_on: &str,
        ends_on: &str,
    ) -> Result<Overview, Error>;
    async fn unblock(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        block_id: Uuid,
    ) -> Result<Overview, Error>;
    async fn export(&self, token: &str) -> Result<Vec<u8>, Error>;
}

#[cfg(test)]
mod tests;
