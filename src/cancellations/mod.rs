mod http;
mod service;
mod store;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use serde::{Deserialize, Serialize, Serializer};
use uuid::Uuid;

use crate::realtime::RealtimeService;
use crate::{stays, web};

pub use http::{
    admin_listings, cancel_stay, get_cancellation, list_stay_reports, pause_listing,
    popular_listings, report_problem, resolve_stay_report, team_cancel, unpause_listing,
};
pub use service::{CancellationService, popular_cities};
pub use store::PostgresCancellationStore;

pub const REPORT_WINDOW: TimeDelta = TimeDelta::hours(24);
pub const HOST_CANCELLATION_LIMIT: i64 = 3;
pub const HOST_CANCELLATION_PERIOD: TimeDelta = TimeDelta::days(365);
pub const POPULARITY_PERIOD: TimeDelta = TimeDelta::days(90);
pub const LISTING_EVENT_KIND: &str = "listing";
pub const BOOKING_EVENT_KIND: &str = "booking";

const MAX_REPORT_CHARS: usize = 4000;
const MAX_NOTE_CHARS: usize = 1000;
const MAX_LISTED_REPORTS: i64 = 100;
const MAX_LISTED_LISTINGS: i64 = 200;
const MAX_POPULAR_LISTINGS: i64 = 10;
const MAX_POPULAR_CITIES: usize = 200;
const MAX_POPULAR_CITY_CHARS: usize = 120;
const MAX_PAUSE_REASON_CHARS: usize = 200;
const JOB_BATCH_SIZE: i32 = 100;
const STATUS_AWAITING_PAYMENT: &str = "awaiting_payment";
const STATUS_REQUESTED: &str = "requested";
const STATUS_CONFIRMED: &str = "confirmed";
const STATUS_COMPLETED: &str = "completed";
const STATUS_CANCELLED: &str = "cancelled";
const SUSPENSION_REASON: &str = "Three host cancellations in 12 months";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Guest,
    Host,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CancelledBy {
    Guest,
    Host,
    Expired,
    Team,
    PaymentFailed,
    DatesTaken,
}

impl CancelledBy {
    pub fn as_str(self) -> &'static str {
        match self {
            CancelledBy::Guest => "guest",
            CancelledBy::Host => "host",
            CancelledBy::Expired => "expired",
            CancelledBy::Team => "team",
            CancelledBy::PaymentFailed => "payment_failed",
            CancelledBy::DatesTaken => "dates_taken",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        [
            Self::Guest,
            Self::Host,
            Self::Expired,
            Self::Team,
            Self::PaymentFailed,
            Self::DatesTaken,
        ]
        .into_iter()
        .find(|by| by.as_str() == value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportStatus {
    Open,
    Resolved,
}

impl ReportStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            ReportStatus::Open => "open",
            ReportStatus::Resolved => "resolved",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        [Self::Open, Self::Resolved]
            .into_iter()
            .find(|status| status.as_str() == value)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Booking {
    pub booking_id: Uuid,
    pub listing_id: Uuid,
    pub listing_title: String,
    pub guest_id: Uuid,
    pub host_id: Uuid,
    pub status: String,
    pub starts_on: NaiveDate,
    pub check_in_time: String,
    pub time_zone: String,
    pub approved_at: Option<DateTime<Utc>>,
    pub cancellation: Option<Cancellation>,
    pub report: Option<Report>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Cancellation {
    #[serde(skip)]
    pub booking_id: Uuid,
    #[serde(skip)]
    pub guest_id: Uuid,
    #[serde(skip)]
    pub host_id: Uuid,
    #[serde(skip)]
    pub listing_id: Uuid,
    pub cancelled_by: CancelledBy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Report {
    pub booking_id: Uuid,
    #[serde(skip)]
    pub guest_id: Uuid,
    #[serde(skip)]
    pub host_id: Uuid,
    pub listing_title: String,
    pub details: String,
    pub status: ReportStatus,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub note: String,
    #[serde(serialize_with = "web::rfc3339")]
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TeamReport {
    #[serde(flatten)]
    pub report: Report,
    pub guest_name: String,
    pub host_name: String,
    pub can_decide: bool,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "web::rfc3339_option"
    )]
    pub resolved_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Options {
    pub booking_id: Uuid,
    pub role: Role,
    pub can_cancel: bool,
    pub can_report: bool,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "web::rfc3339_option"
    )]
    pub report_closes_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancellation: Option<Cancellation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report: Option<Report>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Decision {
    #[serde(deserialize_with = "web::null_as_default")]
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AdminListing {
    pub listing_id: Uuid,
    pub host_id: Uuid,
    pub title: String,
    pub host_name: String,
    pub city: String,
    pub status: String,
    pub paused: bool,
    pub taken_down: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub reason: String,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "web::rfc3339_option"
    )]
    pub paused_at: Option<DateTime<Utc>>,
    pub host_cancellations: i64,
    #[serde(skip)]
    pub cover_photo_key: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub cover_photo_url: String,
}

fn whole_numbers_without_a_point<S: Serializer>(
    value: &f64,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    if value.fract() == 0.0 {
        serializer.serialize_i64(*value as i64)
    } else {
        serializer.serialize_f64(*value)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PopularListing {
    pub listing_id: Uuid,
    pub title: String,
    pub host_name: String,
    pub city: String,
    pub bookings: i64,
    pub reviews: i64,
    #[serde(serialize_with = "whole_numbers_without_a_point")]
    pub rating: f64,
    #[serde(skip)]
    pub cover_photo_key: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub cover_photo_url: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ListingEvent {
    pub listing_id: Uuid,
    pub paused: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExpiredRequest {
    pub booking_id: Uuid,
    pub guest_id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BookingEvent {
    pub booking_id: Uuid,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum Event {
    Booking(BookingEvent),
    Listing(ListingEvent),
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("booking not found")]
    BookingNotFound,
    #[error("this booking can no longer be cancelled here")]
    NotCancellable,
    #[error("problems can be reported from check-in until 24 hours after")]
    ReportClosed,
    #[error("you already reported a problem with this stay")]
    AlreadyReported,
    #[error("invalid report: {0}")]
    InvalidReport(String),
    #[error("not found")]
    NotAdmin,
    #[error("this report was already decided")]
    AlreadyDecided,
    #[error("you are the guest or host on this stay, so another admin has to decide it")]
    PartyToReport,
    #[error("this stay has already started, so it cannot be cancelled here")]
    StayUnderway,
    #[error("this host is banned; lift the ban to reopen the listing")]
    HostBanned,
    #[error("listing not found")]
    ListingNotFound,
    #[error("this listing is already paused")]
    AlreadyPaused,
    #[error("this listing is not paused")]
    NotPaused,
    #[error("give a reason of 1-200 characters")]
    InvalidReason,
    #[error(transparent)]
    Stay(#[from] stays::Error),
    #[error("{0}: {1}")]
    Database(&'static str, #[source] sqlx::Error),
    #[error(transparent)]
    Transaction(#[from] sqlx::Error),
    #[error("context deadline exceeded")]
    TimedOut,
    #[error("{0}")]
    Expiry(String),
}

#[async_trait]
pub trait Store: Send + Sync {
    async fn booking(&self, actor_id: Uuid, booking_id: Uuid) -> Result<Booking, Error>;
    async fn cancel(
        &self,
        actor_id: Uuid,
        cancellation: Cancellation,
        host_cancellations_since: DateTime<Utc>,
    ) -> Result<(), Error>;
    async fn expired_requests(&self, limit: i32) -> Result<Vec<ExpiredRequest>, Error>;
    async fn expire(&self, request: ExpiredRequest) -> Result<(), Error>;
    async fn create_report(&self, report: &Report) -> Result<(), Error>;
    async fn is_admin(&self, account_id: Uuid) -> Result<bool, Error>;
    async fn team_reports(
        &self,
        admin_id: Uuid,
        status: ReportStatus,
        limit: i64,
    ) -> Result<Vec<TeamReport>, Error>;
    async fn suspended_booking(&self, admin_id: Uuid, booking_id: Uuid) -> Result<Booking, Error>;
    async fn team_cancel(
        &self,
        admin_id: Uuid,
        cancellation: Cancellation,
        from_status: &str,
    ) -> Result<(), Error>;
    async fn resolve(
        &self,
        admin_id: Uuid,
        booking_id: Uuid,
        decision: &Decision,
        at: DateTime<Utc>,
    ) -> Result<Report, Error>;
    async fn admin_listings(
        &self,
        admin_id: Uuid,
        cancellations_since: DateTime<Utc>,
        limit: i64,
    ) -> Result<Vec<AdminListing>, Error>;
    async fn popular_listings(
        &self,
        admin_id: Uuid,
        booked_since: DateTime<Utc>,
        cities: &[String],
        limit: i64,
    ) -> Result<Vec<PopularListing>, Error>;
    async fn pause_listing(
        &self,
        admin_id: Uuid,
        listing_id: Uuid,
        reason: &str,
    ) -> Result<Uuid, Error>;
    async fn unpause_listing(
        &self,
        admin_id: Uuid,
        listing_id: Uuid,
        at: DateTime<Utc>,
    ) -> Result<Uuid, Error>;
}

pub trait Publisher: Send + Sync {
    fn publish(&self, user_id: Uuid, kind: &str, event: &Event);
}

impl Publisher for RealtimeService {
    fn publish(&self, user_id: Uuid, kind: &str, event: &Event) {
        RealtimeService::publish(self, user_id, kind, event);
    }
}

#[cfg(test)]
mod tests;
