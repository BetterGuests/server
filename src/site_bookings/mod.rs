mod http;
mod messages;
mod service;
mod store;

use chrono::{DateTime, NaiveDate, Utc};
use serde::Serialize;
use uuid::Uuid;

use crate::host_billing;
use crate::third_party_integrations::pms::{self, SiteReservation};

pub use http::{answer, dispute, disputes, overview, set_cleaning, settle_dispute};
pub use messages::MessageCopier;
pub(crate) use messages::{announce, without_contact_details};
pub use service::Service;
pub use store::PostgresStore;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Hospitable: {0}")]
    Hospitable(#[from] pms::Error),
    #[error("read the guest's contact details: {0}")]
    Contact(anyhow::Error),
    #[error("host fee: {0}")]
    Fee(#[from] host_billing::Error),
    #[error("not found")]
    NotFound,
    #[error("say why in 1 to 1000 characters")]
    InvalidReason,
    #[error("{action}: {source}")]
    Database {
        action: &'static str,
        source: sqlx::Error,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Opened,
    Asked,
    Booked,
    Denied,
    Over,
}

impl State {
    fn from_status(status: &str) -> Self {
        match status {
            "opened" => Self::Opened,
            "asked" => Self::Asked,
            "booked" => Self::Booked,
            "denied" => Self::Denied,
            _ => Self::Over,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MatchedBy {
    Email,
    EmailFromBefore,
    Name,
}

impl MatchedBy {
    fn as_str(self) -> &'static str {
        match self {
            Self::Email | Self::EmailFromBefore => "email",
            Self::Name => "name",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KnownEmails {
    pub sent: Vec<String>,
    pub from_before: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    pub reservation: SiteReservation,
    pub by: MatchedBy,
    pub sure: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Kept {
    pub state: State,
    pub total_cents: Option<i64>,
    pub cleaning_cents: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PostedMessage {
    pub conversation_id: Uuid,
    pub guest_id: Uuid,
    pub host_id: Uuid,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UnclearBooking {
    pub id: Uuid,
    pub listing_id: Uuid,
    pub listing_title: String,
    pub starts_on: NaiveDate,
    pub ends_on: NaiveDate,
    pub confirmation_code: Option<String>,
    pub pms_reservation_id: Option<String>,
    pub total_cents: i64,
    pub own: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TeamView {
    pub disputes: Vec<Dispute>,
    pub without_cleaning: Vec<UnclearBooking>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claimed {
    pub id: Uuid,
    pub listing_id: Uuid,
    pub host_id: Uuid,
    pub guest_id: Uuid,
    pub state: State,
    pub starts_on: NaiveDate,
    pub ends_on: NaiveDate,
    pub reservation_id: Option<String>,
    pub sent_at: DateTime<Utc>,
    pub held_until: DateTime<Utc>,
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
    pub cleaning_cents: Option<i64>,
    pub fee_cents: Option<i64>,
    pub fee_status: Option<String>,
    pub booked_at: Option<DateTime<Utc>>,
    pub sent_at: DateTime<Utc>,
    pub reserved_at: Option<DateTime<Utc>>,
    pub matched_by: Option<String>,
    pub host_agreed: bool,
    pub confirmation_code: Option<String>,
    pub pms_reservation_id: Option<String>,
    pub dispute: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SentBooking {
    pub id: Uuid,
    pub code: String,
    pub listing_id: Uuid,
    pub listing_title: String,
    pub starts_on: NaiveDate,
    pub ends_on: NaiveDate,
    pub status: String,
    pub confirmation_code: Option<String>,
    pub pms_reservation_id: Option<String>,
    pub sent_at: DateTime<Utc>,
    pub fee_cents: Option<i64>,
    pub fee_status: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Dispute {
    pub id: Uuid,
    pub listing_id: Uuid,
    pub listing_title: String,
    pub starts_on: NaiveDate,
    pub ends_on: NaiveDate,
    pub sent_at: DateTime<Utc>,
    pub reserved_at: Option<DateTime<Utc>>,
    pub matched_by: Option<String>,
    pub host_agreed: bool,
    pub confirmation_code: Option<String>,
    pub pms_reservation_id: Option<String>,
    pub total_cents: Option<i64>,
    pub cleaning_cents: Option<i64>,
    pub fee_cents: Option<i64>,
    pub disputed_at: DateTime<Utc>,
    pub reason: String,
    pub own: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Overview {
    pub guests_sent: i64,
    pub bookings: Vec<SiteBooking>,
    pub sent: Vec<SentBooking>,
}

#[cfg(test)]
mod tests;
