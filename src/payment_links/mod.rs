mod http;
mod link;
mod service;
mod store;

use async_trait::async_trait;
use serde::Serialize;
use uuid::Uuid;

use crate::direct_checkout::{self, CheckoutQuote, Stay};

pub use http::{for_booking, get, put, remove};
pub use service::Service;
pub use store::PostgresStore;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ListingLink {
    pub url: String,
    pub fills_dates: bool,
    pub automatic: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkSource {
    Host,
    PropertySystem,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BookingLink {
    pub url: String,
    pub source: LinkSource,
    pub fills_dates: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_cents: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("listing not found")]
    ListingNotFound,
    #[error("booking not found")]
    BookingNotFound,
    #[error("you can pay once the host confirms")]
    NotConfirmed,
    #[error("this place has no payment link yet, so message the host")]
    NoLink,
    #[error("paste the full booking page link, it starts with https://")]
    InvalidLink,
    #[error(transparent)]
    Checkout(direct_checkout::Error),
    #[error("{0}: {1}")]
    Database(&'static str, #[source] sqlx::Error),
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

#[async_trait]
pub trait Store: Send + Sync {
    async fn find(&self, host_id: Uuid, listing_id: Uuid) -> Result<Option<String>, Error>;
    async fn save(&self, host_id: Uuid, listing_id: Uuid, url: &str) -> Result<(), Error>;
    async fn remove(&self, host_id: Uuid, listing_id: Uuid) -> Result<(), Error>;
    async fn for_booking(&self, guest_id: Uuid, booking_id: Uuid) -> Result<Option<String>, Error>;
}

#[async_trait]
pub trait LiveCheckout: Send + Sync {
    async fn offered(&self, listing_id: Uuid) -> anyhow::Result<bool>;
    async fn booked_quote(
        &self,
        host_id: Uuid,
        guest_id: Uuid,
        stay: Stay,
    ) -> Result<CheckoutQuote, direct_checkout::Error>;
}

#[cfg(test)]
mod tests;
