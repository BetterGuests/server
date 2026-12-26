mod http;
mod service;
mod store;

use async_trait::async_trait;
use chrono::NaiveDate;
use serde::Serialize;
use uuid::Uuid;

use crate::stays;

pub use http::{quote, rates, set_rates};
pub use service::{MAX_NIGHTLY_CENTS, MIN_NIGHTLY_CENTS, PricingService, discount_cents};
pub use store::PostgresPricingStore;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Night {
    pub date: String,
    pub price_cents: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Quote {
    pub nights: Vec<Night>,
    pub stay_cents: i64,
    pub total_cents: i64,
    pub minimum_nights: i64,
    pub currency: String,
    pub stay_before_discount_cents: i64,
    pub guest_tier: String,
    pub discount_percent: i64,
    pub discount_cents: i64,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub direct_checkout: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub booking_link: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub pays_here: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Rate {
    pub date: String,
    pub price_cents: Option<i64>,
    pub minimum_nights: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Rates {
    pub base_price_cents: i64,
    pub minimum_nights: i64,
    pub rates: Vec<Rate>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dates {
    pub from: NaiveDate,
    pub to: NaiveDate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Change {
    pub dates: Dates,
    pub price_cents: Option<i64>,
    pub minimum_nights: Option<i64>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("listing not found")]
    ListingNotFound,
    #[error("only the host can change these prices")]
    NotListingOwner,
    #[error("choose a start date and a later end date")]
    InvalidDates,
    #[error("you cannot change prices for past dates")]
    PastDates,
    #[error("change up to one year of dates at a time, within the next two years")]
    RangeTooLong,
    #[error("enter a price from $1 to $100,000")]
    InvalidPrice,
    #[error("the minimum stay must be from 1 to 90 nights")]
    InvalidMinimum,
    #[error("this place has no price yet")]
    Unpriced,
    #[error("work out guest discount: {0}")]
    Discount(#[source] anyhow::Error),
    #[error("{0}: {1}")]
    Check(&'static str, #[source] anyhow::Error),
    #[error(transparent)]
    TimeZone(#[from] stays::Error),
    #[error("{0}: {1}")]
    Database(&'static str, #[source] sqlx::Error),
}

#[async_trait]
pub trait Store: Send + Sync {
    async fn quote(&self, listing_id: Uuid, stay: Dates) -> Result<Quote, Error>;
    async fn time_zone(&self, host_id: Uuid, listing_id: Uuid) -> Result<String, Error>;
    async fn rates(&self, host_id: Uuid, listing_id: Uuid, dates: Dates) -> Result<Rates, Error>;
    async fn set_rates(&self, host_id: Uuid, listing_id: Uuid, change: Change)
    -> Result<(), Error>;
}

#[async_trait]
pub trait GuestDiscounts: Send + Sync {
    async fn guest_discount(
        &self,
        guest_id: Uuid,
        listing_id: Uuid,
    ) -> Result<(String, i64), Error>;
}

#[async_trait]
pub trait GuestPayments: Send + Sync {
    async fn takes_payment(&self, listing_id: Uuid) -> anyhow::Result<bool>;
}

#[async_trait]
pub trait DirectCheckout: Send + Sync {
    async fn offers_direct_checkout(&self, listing_id: Uuid) -> anyhow::Result<bool>;
}

#[async_trait]
pub trait Manager: Send + Sync {
    async fn quote(&self, listing_id: Uuid, stay: Dates) -> Result<Quote, Error>;
    async fn quote_for_guest(
        &self,
        guest_id: Uuid,
        listing_id: Uuid,
        stay: Dates,
    ) -> Result<Quote, Error>;
    async fn rates(&self, host_id: Uuid, listing_id: Uuid, dates: Dates) -> Result<Rates, Error>;
    async fn set_rates(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        change: Change,
    ) -> Result<Rates, Error>;
}

#[cfg(test)]
mod tests;
