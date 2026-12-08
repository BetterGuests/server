mod http;
mod identity;
mod service;
mod shortcuts;
mod store;
mod testers;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use serde::Serialize;
use uuid::Uuid;

use crate::auth::BoxError;
use crate::stays::StayService;

use crate::verification::PostgresVerificationStore;
pub use http::{skip_time, time_skip_stages};
pub use identity::{IdSkipService, id_skip_available, skip_id_check};
pub use service::{TimeSkipService, enabled};
pub use shortcuts::Shortcuts;
pub use store::PostgresTimeSkipStore;
pub use testers::{TESTERS_VARIABLE, Testers, only_testers};

pub const ENABLED_VARIABLE: &str = "TEST_TIME_SKIP";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Arrival,
    Checkout,
    Reviews,
}

impl Stage {
    pub fn as_str(self) -> &'static str {
        match self {
            Stage::Arrival => "arrival",
            Stage::Checkout => "checkout",
            Stage::Reviews => "reviews",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Booking {
    pub status: String,
    pub nights: i32,
    pub time_zone: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Move {
    pub starts_on: NaiveDate,
    pub ends_on: NaiveDate,
    pub check_out_time: String,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("that booking cannot be skipped ahead")]
    NotTestBooking,
    #[error("the host has to confirm the booking before you can skip to that step")]
    StageUnavailable,
    #[error("another booking on this listing covers those dates, so use a different test listing")]
    DatesTaken,
    #[error("TEST_TIME_SKIP only works with a Stripe test key")]
    LiveKey,
    #[error("TEST_SKIP_ACCOUNTS must be \"all\" or a list of Clerk user IDs or account IDs: {0}")]
    InvalidTesters(String),
    #[error("load time zone {0:?}: unknown time zone {0}")]
    UnknownTimeZone(String),
    #[error("{0}: {1}")]
    Database(&'static str, #[source] sqlx::Error),
}

#[async_trait]
pub trait Store: Send + Sync {
    async fn booking(&self, member_id: Uuid, booking_id: Uuid) -> Result<Booking, Error>;
    async fn move_booking(&self, member_id: Uuid, booking_id: Uuid, to: &Move)
    -> Result<(), Error>;
}

#[async_trait]
pub trait StayCompleter: Send + Sync {
    async fn complete_finished(&self) -> Result<i64, BoxError>;
}

#[async_trait]
impl StayCompleter for StayService {
    async fn complete_finished(&self) -> Result<i64, BoxError> {
        Ok(StayService::complete_finished(self).await?)
    }
}

pub type Clock = fn() -> DateTime<Utc>;

#[async_trait]
pub trait PassRecorder: Send + Sync {
    async fn record_pass(
        &self,
        account_id: Uuid,
        reference: &str,
        at: DateTime<Utc>,
    ) -> Result<(), BoxError>;
}

#[async_trait]
impl PassRecorder for PostgresVerificationStore {
    async fn record_pass(
        &self,
        account_id: Uuid,
        reference: &str,
        at: DateTime<Utc>,
    ) -> Result<(), BoxError> {
        PostgresVerificationStore::record_pass(self, account_id, reference, at).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
