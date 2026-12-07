mod http;
mod service;
mod store;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::Serialize;
use uuid::Uuid;

use crate::auth::BoxError;
use crate::web;

pub use crate::user_map::AdminChecker;
pub use http::team_event_feed;
pub use service::TeamEventsService;
pub use store::PostgresTeamEventsStore;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    BookingRequested,
    BookingCancelled,
    StayReported,
    ReviewPosted,
    ListingPublished,
    ListingPaused,
    DocumentSent,
}

pub const ALL_KINDS: [Kind; 7] = [
    Kind::BookingRequested,
    Kind::BookingCancelled,
    Kind::StayReported,
    Kind::ReviewPosted,
    Kind::ListingPublished,
    Kind::ListingPaused,
    Kind::DocumentSent,
];

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::BookingRequested => "booking_requested",
            Kind::BookingCancelled => "booking_cancelled",
            Kind::StayReported => "stay_reported",
            Kind::ReviewPosted => "review_posted",
            Kind::ListingPublished => "listing_published",
            Kind::ListingPaused => "listing_paused",
            Kind::DocumentSent => "document_sent",
        }
    }

    pub fn parse(value: &str) -> Option<Kind> {
        ALL_KINDS.into_iter().find(|kind| kind.as_str() == value)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Event {
    pub kind: Kind,
    #[serde(serialize_with = "web::rfc3339")]
    pub at: DateTime<Utc>,
    pub ref_id: Uuid,
    pub listing_id: Option<Uuid>,
    pub listing_title: String,
    pub city: String,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub amount_cents: i32,
    pub currency: String,
    pub guest_account_id: Option<Uuid>,
    pub host_account_id: Option<Uuid>,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    pub since: DateTime<Utc>,
    pub kinds: Vec<Kind>,
    pub limit: i64,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("not found")]
    NotAdmin,
    #[error("unknown event kind: {0}")]
    InvalidKind(String),
    #[error("check admin: {0}")]
    CheckAdmin(BoxError),
    #[error("read team events: {0}: {1}")]
    Database(&'static str, #[source] sqlx::Error),
}

#[async_trait]
pub trait Store: Send + Sync {
    async fn events(&self, admin_id: Uuid, query: &Query) -> Result<Vec<Event>, Error>;
}

#[cfg(test)]
mod tests;
