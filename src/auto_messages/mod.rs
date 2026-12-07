mod http;
mod service;
mod store;

use std::borrow::Cow;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::stays::{ArrivalDetails, Schedule};
use crate::web;

pub use http::{
    AutoMessageApi, create_auto_message, delete_auto_message, list_auto_messages,
    update_auto_message,
};
pub use service::AutoMessageService;
pub use store::PostgresAutoMessageStore;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Trigger(Cow<'static, str>);

impl Trigger {
    pub const BOOKING_CONFIRMED: Self = Self(Cow::Borrowed("booking_confirmed"));
    pub const BEFORE_CHECK_IN: Self = Self(Cow::Borrowed("before_check_in"));
    pub const CHECK_IN_DAY: Self = Self(Cow::Borrowed("check_in_day"));
    pub const CHECK_OUT_EVE: Self = Self(Cow::Borrowed("check_out_eve"));
    pub const CHECK_OUT_DAY: Self = Self(Cow::Borrowed("check_out_day"));

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for Trigger {
    fn from(value: String) -> Self {
        Self(Cow::Owned(value))
    }
}

pub const FILL_GUEST_NAME: &str = "{guest_name}";
pub const FILL_LISTING_TITLE: &str = "{listing_title}";
pub const FILL_CHECK_IN_TIME: &str = "{check_in_time}";
pub const FILL_CHECK_OUT_TIME: &str = "{check_out_time}";
pub const FILL_ENTRY_INSTRUCTIONS: &str = "{entry_instructions}";
pub const FILL_ENTRY_CODE: &str = "{entry_code}";
pub const FILL_WIFI_NAME: &str = "{wifi_name}";
pub const FILL_WIFI_PASSWORD: &str = "{wifi_password}";
pub const FILL_CHECKOUT_INSTRUCTIONS: &str = "{checkout_instructions}";

pub const PRIVATE_NOTICE: &str = "Your host sent private stay details. They show here from 48 hours before check-in until checkout, once free cancellation has ended.";

pub const MAX_PER_LISTING: i64 = 10;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Input {
    #[serde(deserialize_with = "web::null_as_default")]
    pub name: String,
    #[serde(deserialize_with = "web::null_as_default")]
    pub trigger: Trigger,
    #[serde(deserialize_with = "web::null_as_default")]
    pub body: String,
    #[serde(deserialize_with = "web::null_as_default")]
    pub private: bool,
    #[serde(deserialize_with = "web::null_as_default")]
    pub enabled: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct AutoMessage {
    pub id: Uuid,
    pub listing_id: Option<Uuid>,
    #[serde(flatten)]
    pub input: Input,
    #[serde(serialize_with = "web::rfc3339")]
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Overview {
    pub listing_title: String,
    pub messages: Vec<AutoMessage>,
    pub suggestions: Vec<Input>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub booking_id: Uuid,
    pub auto_message_id: Uuid,
    pub trigger: Trigger,
    pub body: String,
    pub private: bool,
    pub quotes_secret: bool,
    pub has_arrival_guide: bool,
    pub has_entry_code: bool,
    pub active_since: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub confirmed_at: DateTime<Utc>,
    pub starts_on: NaiveDate,
    pub ends_on: NaiveDate,
    pub schedule: Schedule,
    pub guest_name: String,
    pub listing_title: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outgoing {
    pub message_id: Uuid,
    pub conversation_id: Uuid,
    pub body: String,
    pub private_body: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Posted {
    pub conversation_id: Uuid,
    pub guest_id: Uuid,
    pub host_id: Uuid,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sealed {
    pub message_id: Uuid,
    pub template: String,
    pub viewer_is_host: bool,
    pub booking_status: String,
    pub starts_on: NaiveDate,
    pub ends_on: NaiveDate,
    pub schedule: Schedule,
    pub checked_out_at: Option<DateTime<Utc>>,
    pub approved_at: Option<DateTime<Utc>>,
    pub guest_name: String,
    pub listing_title: String,
    pub arrival: ArrivalDetails,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("listing not found")]
    ListingNotFound,
    #[error("automatic message not found")]
    MessageNotFound,
    #[error("invalid automatic message: {0}")]
    InvalidMessage(String),
    #[error("a listing can have 10 automatic messages, so delete one first")]
    TooMany,
    #[error("{0}: {1}")]
    Database(&'static str, #[source] sqlx::Error),
    #[error(transparent)]
    Stay(#[from] crate::stays::Error),
    #[error("read time of day {0:?}: {1}")]
    TimeOfDay(String, #[source] chrono::ParseError),
    #[error("{0}")]
    Send(String),
}

impl From<sqlx::Error> for Error {
    fn from(source: sqlx::Error) -> Self {
        Self::Database("automatic message storage", source)
    }
}

#[async_trait]
pub trait Store: Send + Sync {
    async fn overview(&self, host_id: Uuid, listing_id: Option<Uuid>) -> Result<Overview, Error>;
    async fn create(
        &self,
        host_id: Uuid,
        message: &AutoMessage,
        at: DateTime<Utc>,
    ) -> Result<(), Error>;
    async fn update(
        &self,
        host_id: Uuid,
        message: &AutoMessage,
        at: DateTime<Utc>,
    ) -> Result<(), Error>;
    async fn delete(
        &self,
        host_id: Uuid,
        listing_id: Option<Uuid>,
        message_id: Uuid,
    ) -> Result<(), Error>;
}

#[async_trait]
pub trait Outbox: Send + Sync {
    async fn candidates(
        &self,
        after_booking: Uuid,
        after_message: Uuid,
        limit: i32,
    ) -> Result<Vec<Candidate>, Error>;
    async fn post(
        &self,
        candidate: &Candidate,
        outgoing: &Outgoing,
    ) -> Result<Option<Posted>, Error>;
}

#[async_trait]
pub trait Vault: Send + Sync {
    async fn sealed(&self, viewer_id: Uuid, message_ids: &[Uuid]) -> Result<Vec<Sealed>, Error>;
}

#[async_trait]
pub trait Manager: Send + Sync {
    async fn overview(&self, host_id: Uuid, listing_id: Option<Uuid>) -> Result<Overview, Error>;
    async fn create(
        &self,
        host_id: Uuid,
        listing_id: Option<Uuid>,
        input: Input,
    ) -> Result<AutoMessage, Error>;
    async fn update(
        &self,
        host_id: Uuid,
        listing_id: Option<Uuid>,
        message_id: Uuid,
        input: Input,
    ) -> Result<AutoMessage, Error>;
    async fn delete(
        &self,
        host_id: Uuid,
        listing_id: Option<Uuid>,
        message_id: Uuid,
    ) -> Result<(), Error>;
}

#[cfg(test)]
mod tests;
