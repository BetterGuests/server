mod http;
mod service;
mod store;

use chrono::{DateTime, NaiveDate, Utc};
use serde::Serialize;
use uuid::Uuid;

use crate::host_billing;
use crate::third_party_integrations::repull;

pub use http::overview;
pub use service::Service;
pub use store::PostgresStore;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    PropertySystem(#[from] repull::Error),
    #[error("read the guest's contact details: {0}")]
    Contact(anyhow::Error),
    #[error("host fee: {0}")]
    Fee(#[from] host_billing::Error),
    #[error("{action}: {source}")]
    Database {
        action: &'static str,
        source: sqlx::Error,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claimed {
    pub id: Uuid,
    pub listing_id: Uuid,
    pub host_id: Uuid,
    pub guest_id: Uuid,
    pub starts_on: NaiveDate,
    pub ends_on: NaiveDate,
    pub reservation_id: Option<i64>,
    pub last_look: bool,
    pub before_stay: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SiteBooking {
    pub id: Uuid,
    pub listing_id: Uuid,
    pub listing_title: String,
    pub starts_on: NaiveDate,
    pub ends_on: NaiveDate,
    pub status: String,
    pub total_cents: Option<i64>,
    pub fee_cents: Option<i64>,
    pub fee_status: Option<String>,
    pub booked_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Overview {
    pub guests_sent: i64,
    pub bookings: Vec<SiteBooking>,
}

#[cfg(test)]
mod tests;
