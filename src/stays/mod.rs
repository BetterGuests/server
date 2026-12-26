mod arrival;
mod http;
mod service;
mod store;

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use serde::Serialize;
use uuid::Uuid;

use crate::web;

pub use arrival::arrival_opens_at;
pub use http::{check_in, check_out, get_guide, get_stay, save_guide};
pub use service::{StayService, date_in, moment};
pub use store::{PostgresStayStore, STARTED_STAY_CONDITION};

pub const MAX_NIGHTS: i64 = 90;
pub const ARRIVAL_LEAD_TIME: TimeDelta = TimeDelta::hours(48);
pub const FREE_AFTER_APPROVAL: TimeDelta = TimeDelta::hours(4);
pub const CHECK_OUT_LEAD_TIME: TimeDelta = TimeDelta::hours(3);
pub const DEFAULT_CHECK_IN_TIME: &str = "15:00";
pub const DEFAULT_CHECK_OUT_TIME: &str = "11:00";
pub const EARLIEST_CHECK_IN_TIME: &str = "14:00";
pub const LATEST_CHECK_IN_TIME: &str = "18:00";
pub const EARLIEST_CHECK_OUT_TIME: &str = "10:00";
pub const LATEST_CHECK_OUT_TIME: &str = "12:00";
pub const DEFAULT_TIME_ZONE: &str = "America/New_York";

pub(crate) const STATUS_AWAITING_PAYMENT: &str = "awaiting_payment";
pub(crate) const STATUS_REQUESTED: &str = "requested";
pub(crate) const STATUS_PENDING: &str = "pending";
pub(crate) const STATUS_CONFIRMED: &str = "confirmed";
pub(crate) const STATUS_COMPLETED: &str = "completed";

pub type Clock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Guest,
    Host,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    AwaitingConfirmation,
    Upcoming,
    ArrivalReady,
    CheckInOpen,
    CheckedIn,
    CheckedOut,
    Completed,
    Cancelled,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Schedule {
    pub check_in_time: String,
    pub check_out_time: String,
    pub time_zone: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ArrivalDetails {
    pub entry_instructions: String,
    pub entry_code: String,
    pub wifi_name: String,
    pub wifi_password: String,
    pub checkout_instructions: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Address {
    pub line1: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub line2: String,
    pub city: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub region: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub postal_code: String,
    pub country_code: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ArrivalGuide {
    pub listing_id: Uuid,
    pub listing_title: String,
    pub saved: bool,
    #[serde(flatten)]
    pub schedule: Schedule,
    #[serde(flatten)]
    pub details: ArrivalDetails,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GuideInput {
    pub schedule: Schedule,
    pub details: ArrivalDetails,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub booking_id: Uuid,
    pub listing_id: Uuid,
    pub listing_title: String,
    pub guest_id: Uuid,
    pub host_id: Uuid,
    pub status: String,
    pub starts_on: NaiveDate,
    pub ends_on: NaiveDate,
    pub approved_at: Option<DateTime<Utc>>,
    pub schedule: Schedule,
    pub checked_in_at: Option<DateTime<Utc>>,
    pub checked_out_at: Option<DateTime<Utc>>,
    pub payment_due: bool,
    pub arrival: Option<ArrivalDetails>,
    pub address: Address,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct View {
    pub booking_id: Uuid,
    pub listing_id: Uuid,
    pub listing_title: String,
    pub role: Role,
    pub phase: Phase,
    pub starts_on: String,
    pub ends_on: String,
    #[serde(serialize_with = "web::rfc3339")]
    pub check_in_at: DateTime<Utc>,
    #[serde(serialize_with = "web::rfc3339")]
    pub check_out_at: DateTime<Utc>,
    #[serde(serialize_with = "web::rfc3339")]
    pub arrival_opens_at: DateTime<Utc>,
    #[serde(serialize_with = "web::rfc3339")]
    pub check_out_opens_at: DateTime<Utc>,
    #[serde(flatten)]
    pub schedule: Schedule,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "web::rfc3339_option"
    )]
    pub checked_in_at: Option<DateTime<Utc>>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "web::rfc3339_option"
    )]
    pub checked_out_at: Option<DateTime<Utc>>,
    pub can_check_in: bool,
    pub can_check_out: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arrival: Option<ArrivalDetails>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<Address>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("stay not found")]
    StayNotFound,
    #[error("listing not found")]
    ListingNotFound,
    #[error("invalid arrival guide: {0}")]
    InvalidGuide(String),
    #[error("only the guest can do that")]
    GuestOnly,
    #[error("check-in is not open for this stay")]
    CheckInClosed,
    #[error("check-out is not open for this stay")]
    CheckOutClosed,
    #[error("a guest is staying, so check-in times and time zone cannot change until they leave")]
    ScheduleLocked,
    #[error("time must look like 16:00")]
    UnknownTimeOfDay,
    #[error("load time zone {0:?}: unknown time zone {0}")]
    UnknownTimeZone(String),
    #[error("{0}: {1}")]
    Database(&'static str, #[source] sqlx::Error),
    #[error("complete finished stays: {0}")]
    Completion(#[source] Box<Error>),
}

#[async_trait]
pub trait StayStore: Send + Sync {
    async fn stay(&self, actor_id: Uuid, booking_id: Uuid) -> Result<Record, Error>;
    async fn check_in(
        &self,
        guest_id: Uuid,
        booking_id: Uuid,
        at: DateTime<Utc>,
    ) -> Result<(), Error>;
    async fn check_out(
        &self,
        guest_id: Uuid,
        booking_id: Uuid,
        at: DateTime<Utc>,
    ) -> Result<(), Error>;
    async fn complete_finished(&self, batch_size: i32) -> Result<i64, Error>;
}

#[async_trait]
pub trait GuideStore: Send + Sync {
    async fn guide(&self, host_id: Uuid, listing_id: Uuid) -> Result<ArrivalGuide, Error>;
    async fn save_guide(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        input: &GuideInput,
        at: DateTime<Utc>,
    ) -> Result<(), Error>;
}

pub trait Nudger: Send + Sync {
    fn nudge(&self);
}

#[cfg(test)]
mod tests;
